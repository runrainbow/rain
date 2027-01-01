//! `rain dev` on native code (docs/dev.md, "Native dev mode"): the program
//! is a dev build (`rain build --fast`) running as a child process, and
//! each edit becomes a patch it loads.
//!
//! The child connects to a Unix socket this side listens on
//! (`RAIN_DEV_SOCKET`); its runtime answers `load PATH` with `ok` or
//! `error ...` (runtime/rain_rt.c, `dev_agent`). When the socket closes,
//! the program has ended.
//!
//! With `--api`, a snapshot is a copy of the stopped program made with
//! `fork()`, waiting on a connection of its own; rolling back makes a copy
//! of it the program (docs/dev.md, "Snapshots").

use crate::native;
use rain_codegen_llvm as codegen;
use rain_diagnostics::SourceMap;
use rain_mir::FnId;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A running dev build.
pub struct Running {
    /// The program as it runs: what it started as, with each patch merged
    /// in ([`rain_mir::hotswap::merge`]).
    mir: rain_mir::Program,
    index: rain_mir::hotswap::Index,
    /// The process `rain dev` started.
    first: Child,
    /// After a rollback, the program is a snapshot's copy instead: its
    /// process id and the snapshot (by index) that started it.
    live: Option<(u32, usize)>,
    agent: Agent,
    /// Where every process of the program connects: the first, each
    /// snapshot, each copy a rollback starts.
    listener: UnixListener,
    sock: PathBuf,
    /// Called when the program ends.
    ended: Ended,
    /// How the processes snapshots started have ended, by id (`None`: a
    /// signal).
    exits: Exits,
    snapshots: Vec<Snapshot>,
    /// Every patch loaded, in order, for a rollback to load again (only
    /// with `--api`).
    loaded: Vec<Loaded>,
    exe: PathBuf,
    /// Where patches are written.
    dir: PathBuf,
    /// The last patch's number.
    patches: u32,
    /// Every trampoline symbol the program defines, patches included.
    symbols: BTreeSet<String>,
    /// The frames the last inspect found ([`crate::native_inspect`]).
    frames: Vec<crate::native_inspect::Frame>,
    /// Set when a patch failed after its merge: the program and what this
    /// side thinks it holds no longer agree, so it has to restart.
    broken: bool,
    /// Swaps of edited code so far (`Os.dev_swaps`), which a rollback
    /// keeps, as the interpreter does.
    swaps: i64,
    /// The diagnostics the program has (`Os.dev_diagnostics`).
    diagnostics: String,
    opts: codegen::Options,
    /// On macOS (arm64), loading patches into memory instead of with
    /// `dlopen` ([`crate::macho`]); `None` once it failed, or elsewhere.
    loader: Option<Loader>,
    /// What rendering its panics takes, kept current after each swap.
    positions: Positions,
}

type Ended = Arc<dyn Fn() + Send + Sync>;
type Exits = Arc<Mutex<BTreeMap<u32, Option<i32>>>>;

/// What a panic report from the program needs (docs/dev.md, "Panic
/// positions"): its code records each site relative to its function, so
/// the report is made here from the source as it is now and each
/// function's span now, by symbol. A function an edit above it moved keeps
/// its code; only its span here changes.
#[derive(Default)]
struct PanicPositions {
    map: SourceMap,
    spans: BTreeMap<String, rain_diagnostics::Span>,
}

type Positions = Arc<Mutex<PanicPositions>>;

impl PanicPositions {
    /// The program's functions' spans now, and the source they're in.
    fn update(&mut self, mir: &rain_mir::Program, map: &SourceMap) {
        self.map = map.clone();
        self.spans = crate::panic::function_spans(mir);
    }

    /// A raw panic report (runtime/rain_rt.c, `panic_exit`) as it's shown.
    fn render(&self, raw: &str) -> String {
        let raw = raw.trim_end_matches('\n');
        let raw = raw.strip_prefix("\u{1e}rain-panic ").unwrap_or(raw);
        match self.parse(raw) {
            Some(p) => rain_diagnostics::render::human(
                &self.map,
                &[crate::panic_diagnostic(&self.map, &p)],
            ),
            None => format!("{raw}\n"),
        }
    }

    /// A raw panic report, its relative positions made absolute.
    fn parse(&self, raw: &str) -> Option<crate::panic::Panic> {
        crate::parse_raw_panic_at(&self.map, raw, &|key| self.spans.get(key).copied())
    }
}

/// A snapshot: a copy of the program, waiting.
struct Snapshot {
    /// Its connection.
    agent: Agent,
    /// How many patches the program had loaded when it was taken.
    patches: usize,
    /// The loader as it was then.
    loader: Option<Loader>,
}

/// A loaded patch.
#[derive(Clone)]
enum Loaded {
    Memory(Rc<Vec<u8>>),
    Library(PathBuf),
}

/// The connection to the program's command thread (or a snapshot's).
struct Agent {
    /// This side of the socket, for writing.
    socket: UnixStream,
    /// The answers, one per line, read by a thread of their own; `None`
    /// once the socket closed.
    answers: mpsc::Receiver<Option<String>>,
    /// Set once the process is being replaced: its end then isn't the
    /// program's.
    retired: Arc<AtomicBool>,
}

impl Agent {
    /// Reads `socket`'s answers on a thread of its own, which calls
    /// `ended` when it closes (unless retired). `ended PID CODE` lines,
    /// from a snapshot, go to `exits`.
    fn new(
        socket: UnixStream,
        ended: Ended,
        exits: Exits,
        positions: Positions,
    ) -> Result<Agent, String> {
        socket
            .set_nonblocking(false)
            .map_err(|e| format!("socket: {e}"))?;
        let reader = socket.try_clone().map_err(|e| format!("socket: {e}"))?;
        let (tx, answers) = mpsc::channel();
        let retired = Arc::new(AtomicBool::new(false));
        let gone = Arc::clone(&retired);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let l = buf.trim_end_matches('\n').to_string();
                // A panic's report (`panic LEN`, then the bytes), shown
                // before the program's end is: lines are read in order.
                if let Some(n) = l
                    .strip_prefix("panic ")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    let mut raw = vec![0; n];
                    if reader.read_exact(&mut raw).is_err() {
                        break;
                    }
                    let text = String::from_utf8_lossy(&raw);
                    let shown = positions
                        .lock()
                        .map(|p| p.render(&text))
                        .unwrap_or_default();
                    eprint!("{shown}");
                    continue;
                }
                if let Some(rest) = l.strip_prefix("ended ") {
                    let mut w = rest.split(' ').map(str::parse::<i64>);
                    if let (Some(Ok(pid)), Some(Ok(code))) = (w.next(), w.next())
                        && let Ok(mut e) = exits.lock()
                    {
                        e.insert(pid as u32, (code >= 0).then_some(code as i32));
                    }
                    continue;
                }
                if tx.send(Some(l)).is_err() {
                    return;
                }
            }
            let _ = tx.send(None);
            if !gone.load(Ordering::SeqCst) {
                ended();
            }
        });
        Ok(Agent {
            socket,
            answers,
            retired,
        })
    }

    /// Reads the line a process connects with (`WHAT PID`) and returns
    /// its id.
    fn hello(&mut self, what: &str) -> Result<u32, String> {
        let line = self.recv()?;
        line.strip_prefix(what)
            .and_then(|r| r.strip_prefix(' '))
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| format!("unexpected greeting: {line}"))
    }

    /// Sends one line.
    fn send(&mut self, line: &str) -> Result<(), String> {
        let gone = |_| "the program has ended".to_string();
        self.socket.write_all(line.as_bytes()).map_err(gone)?;
        self.socket.write_all(b"\n").map_err(gone)?;
        self.socket.flush().map_err(gone)
    }

    /// The next answer, as it came.
    fn recv(&mut self) -> Result<String, String> {
        match self.answers.recv_timeout(Duration::from_secs(30)) {
            Ok(Some(a)) => Ok(a),
            Ok(None) | Err(_) => Err("the program has ended".into()),
        }
    }

    /// Sends a command (and bytes after it) and returns the answer after
    /// `ok`.
    fn request(&mut self, line: &str, bytes: Option<&[u8]>) -> Result<String, String> {
        let gone = |_| "the program has ended".to_string();
        self.socket.write_all(line.as_bytes()).map_err(gone)?;
        self.socket.write_all(b"\n").map_err(gone)?;
        if let Some(b) = bytes {
            self.socket.write_all(b).map_err(gone)?;
        }
        self.socket.flush().map_err(gone)?;
        match self.answers.recv_timeout(Duration::from_secs(30)) {
            Ok(Some(a)) if a == "ok" => Ok(String::new()),
            Ok(Some(a)) if a.starts_with("ok ") => Ok(a[3..].to_string()),
            Ok(Some(a)) => Err(a.strip_prefix("error ").unwrap_or(&a).to_string()),
            Ok(None) | Err(_) => Err("the program has ended".into()),
        }
    }

    /// `len` bytes of the program's memory at `addr`.
    fn read(&mut self, addr: u64, len: usize) -> Result<Vec<u8>, String> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let hex = self.request(&format!("read {addr} {len}"), None)?;
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|e| e.to_string()))
            .collect()
    }
}

/// The state of [`crate::macho`]'s loading into the running program.
#[derive(Clone)]
struct Loader {
    program: Rc<crate::macho::Program>,
    /// Where the program's Mach-O header is.
    base: u64,
    /// The next free addresses of the program's patch regions.
    text: u64,
    data: u64,
    /// What earlier patches defined.
    defined: BTreeMap<String, u64>,
    /// What `dlsym` found in the program, for the system's libraries.
    system: BTreeMap<String, u64>,
}

/// Removes the folders of `rain dev` processes that are gone (killed, so
/// they couldn't clean up): each is named after its process. Folders of
/// older versions (named by a hash) go too.
fn remove_abandoned(all: &Path) {
    let Ok(entries) = std::fs::read_dir(all) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // Only folders `rain dev` names: a process id, or a hash from an
        // older version; anything else in the folder is left alone.
        let ours = !name.is_empty()
            && (name.bytes().all(|b| b.is_ascii_digit())
                || (name.len() >= 16 && name.bytes().all(|b| b.is_ascii_hexdigit())));
        if !ours {
            continue;
        }
        let alive = match name.parse::<i32>() {
            Ok(pid) if pid as u32 == std::process::id() => true,
            Ok(pid) => crate::sys::process_exists(pid),
            _ => false,
        };
        if !alive {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// A temporary socket path, short enough for `sun_path` (104 bytes on
/// macOS).
fn socket_path(tag: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let base = if Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    // In a folder only this user can enter, so another user can't connect
    // to a socket (whose protocol loads code) whatever the umask (security
    // review 2026-10-30).
    let private = base.join(format!("rain-dev-{}", crate::sys::current_uid()));
    let dir = match crate::native::private_dir(&private) {
        Ok(()) => {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700));
            private
        }
        // Someone else holds that name (it's predictable): a fresh
        // private folder instead, never /tmp itself, where the socket
        // would be guarded only by the umask.
        Err(why) => {
            static FALLBACK: std::sync::OnceLock<Result<PathBuf, String>> =
                std::sync::OnceLock::new();
            let fallback = FALLBACK.get_or_init(|| {
                let uid = crate::sys::current_uid();
                crate::native::fresh_private_dir(&base, &format!("rain-dev-{uid}"))
                    .map_err(|e| e.to_string())
            });
            match fallback {
                Ok(d) => {
                    eprintln!(
                        "warning: {why}; using {} for rain dev's sockets",
                        d.display()
                    );
                    d.clone()
                }
                Err(e) => {
                    eprintln!(
                        "warning: {why}, and {e}; using {} for rain dev's sockets",
                        base.display()
                    );
                    base
                }
            }
        }
    };
    dir.join(format!("{}-{tag}{n}.sock", std::process::id()))
}

/// The next connection to `listener`, within `limit`; `check` may give up
/// sooner with a reason.
fn accept(
    listener: &UnixListener,
    limit: Duration,
    mut check: impl FnMut() -> Option<String>,
) -> Result<UnixStream, String> {
    let started = Instant::now();
    loop {
        match listener.accept() {
            Ok((s, _)) => return Ok(s),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(why) = check() {
                    return Err(why);
                }
                if started.elapsed() > limit {
                    return Err("the program didn't connect to rain dev".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(format!("socket: {e}")),
        }
    }
}

impl Running {
    /// Builds `mir` as a dev build and starts it. `ended` is called once,
    /// from another thread, when the program ends.
    pub fn start(
        hir: &rain_hir::Program,
        mir: rain_mir::Program,
        map: &SourceMap,
        name: &str,
        inspect: bool,
        ended: impl Fn() + Send + Sync + 'static,
    ) -> Result<Running, String> {
        let opts = codegen::Options {
            triple: native::cc_triple(),
            dev: true,
            inspect,
            relative_sites: true,
            panic_abort: crate::panic_abort(),
            ..Default::default()
        };
        let all = native::cache_dir().join("dev");
        remove_abandoned(&all);
        let dir = all.join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "can't create {}: {}",
                dir.display(),
                crate::drop::io_reason(&e)
            )
        })?;
        let exe = dir.join(name);
        crate::timed("native dev build", || {
            native::build(hir, &mir, map, &exe, &opts).map(|_| ())
        })?;
        let sock = socket_path("");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock)
            .map_err(|e| format!("can't listen on {}: {e}", sock.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("socket: {e}"))?;
        let mut child = Command::new(&exe)
            .args(crate::PROGRAM_ARGS.get().into_iter().flatten())
            .env("RAIN_DEV_SOCKET", &sock)
            // One thread unless `--threads` says otherwise, whatever the
            // environment holds: parallel scopes run as in the interpreter,
            // and snapshots (which need one thread) work.
            .env(
                "RAIN_THREADS",
                crate::DEV_THREADS.get().copied().unwrap_or(1).to_string(),
            )
            .spawn()
            .map_err(|e| format!("can't run {}: {e}", exe.display()))?;
        // The runtime connects before running anything.
        let stream = accept(&listener, Duration::from_secs(10), || {
            child
                .try_wait()
                .ok()
                .flatten()
                .map(|status| format!("the program ended before it started ({status})"))
        });
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&sock);
                return Err(e);
            }
        };
        let ended: Ended = Arc::new(ended);
        let exits: Exits = Arc::default();
        let positions: Positions = Arc::default();
        if let Ok(mut p) = positions.lock() {
            p.update(&mir, map);
        }
        let mut agent = Agent::new(
            stream,
            Arc::clone(&ended),
            Arc::clone(&exits),
            Arc::clone(&positions),
        )?;
        agent.hello("live")?;
        let index = rain_mir::hotswap::Index::new(&mir);
        let symbols = mir
            .funcs
            .iter()
            .filter(|f| !f.check_only)
            .map(|f| f.symbol.clone())
            .collect();
        Ok(Running {
            mir,
            index,
            first: child,
            live: None,
            agent,
            listener,
            sock,
            ended,
            exits,
            snapshots: Vec::new(),
            loaded: Vec::new(),
            exe,
            dir,
            patches: 0,
            symbols,
            frames: Vec::new(),
            broken: false,
            swaps: 0,
            diagnostics: rain_diagnostics::render::NO_DIAGNOSTICS.to_string(),
            opts,
            loader: None,
            positions,
        })
        .map(|mut r| {
            if cfg!(all(target_os = "macos", target_arch = "aarch64"))
                && std::env::var_os("RAIN_DEV_DLOPEN").is_none()
            {
                r.loader = r.start_loader().ok();
            }
            r
        })
    }

    /// Reads the program's symbols and asks it for memory for patches.
    fn start_loader(&mut self) -> Result<Loader, String> {
        let bytes = std::fs::read(&self.exe).map_err(|e| format!("can't read the program: {e}"))?;
        let program = crate::macho::program(&bytes)?;
        let reply = self.request("region", None)?;
        let nums: Vec<u64> = reply.split(' ').filter_map(|w| w.parse().ok()).collect();
        let [base, text, data] = nums[..] else {
            return Err(format!("unexpected answer: {reply}"));
        };
        Ok(Loader {
            program: Rc::new(program),
            base,
            text,
            data,
            defined: BTreeMap::new(),
            system: BTreeMap::new(),
        })
    }

    /// Sends a command (and bytes after it) and returns the answer after
    /// `ok`.
    fn request(&mut self, line: &str, bytes: Option<&[u8]>) -> Result<String, String> {
        self.agent.request(line, bytes)
    }

    /// A raw panic report from the program (an eval's, say), its
    /// positions made absolute.
    pub fn parse_panic(&self, raw: &str) -> Option<crate::panic::Panic> {
        let raw = raw.trim_end_matches('\n');
        let raw = raw.strip_prefix("\u{1e}rain-panic ").unwrap_or(raw);
        self.positions.lock().ok()?.parse(raw)
    }

    /// Stops the program at its safe points and reads its fibers, frames
    /// and locals (`GET /inspect`); it goes on afterwards. The second value
    /// is false if a thread didn't stop (it was in a system call). Frame
    /// ids index what [`Running::frame`] returns until the next inspect.
    pub fn inspect(
        &mut self,
        map: &SourceMap,
    ) -> Result<(Vec<crate::native_inspect::FiberInfo>, bool), String> {
        if !self.opts.inspect {
            return Err("this build can't be inspected".into());
        }
        let stopped = self.agent.request("pause", None)? == "stopped";
        let Running { mir, agent, .. } = self;
        let result = (|| -> Result<_, String> {
            let fibers = crate::native_inspect::parse_fibers(&agent.request("fibers", None)?);
            let mut read = |addr: u64, len: usize| agent.read(addr, len);
            let mut frames = Vec::new();
            let info = crate::native_inspect::inspect(mir, map, &fibers, &mut read, &mut frames)?;
            Ok((info, frames))
        })();
        let _ = self.agent.request("resume", None);
        let (info, frames) = result?;
        self.frames = frames;
        Ok((info, stopped))
    }

    /// Links `obj` into the program's memory and runs its constructor.
    fn load_in_memory(&mut self, obj: &[u8]) -> Result<(), String> {
        let mut l = self.loader.take().ok_or("no loader")?;
        let result = self.load_with(&mut l, obj);
        // Kept after a failure too: the regions and symbols stay valid.
        self.loader = Some(l);
        result
    }

    fn load_with(&mut self, l: &mut Loader, obj: &[u8]) -> Result<(), String> {
        let image = loop {
            let target = crate::macho::Target {
                program: &l.program,
                loaded_base: l.base,
                patches: &l.defined,
                text_at: l.text,
                data_at: l.data,
            };
            match crate::macho::link(obj, &target, &l.system)? {
                Ok(image) => break image,
                Err(missing) => {
                    // From the system's libraries: ask the program.
                    let mut q = String::from("sym\n");
                    for name in &missing {
                        q.push_str(name.strip_prefix('_').unwrap_or(name));
                        q.push('\n');
                    }
                    let reply = self.request(&q, None)?;
                    let addrs: Vec<u64> = reply.split(' ').filter_map(|w| w.parse().ok()).collect();
                    for (name, a) in missing.iter().zip(&addrs) {
                        if *a == 0 {
                            return Err(format!("the program has no `{name}`"));
                        }
                        l.system.insert(name.clone(), *a);
                    }
                }
            }
        };
        let (text_at, data_at) = (l.text, l.data);
        if !image.text.is_empty() {
            self.request(
                &format!("write {text_at} {}", image.text.len()),
                Some(&image.text),
            )?;
            self.request(&format!("exec {text_at} {}", image.text.len()), None)?;
        }
        if !image.data.is_empty() {
            self.request(
                &format!("write {data_at} {}", image.data.len()),
                Some(&image.data),
            )?;
        }
        l.text = (text_at + image.text.len() as u64).div_ceil(16384) * 16384;
        l.data = (data_at + image.data.len() as u64).div_ceil(64) * 64;
        l.defined.extend(image.defined);
        // The unwinder learns the patch's frames before any of it runs.
        for f in image.frames {
            self.request(&format!("frame {f}"), None)?;
        }
        for f in image.inits {
            self.request(&format!("call {f}"), None)?;
        }
        Ok(())
    }

    /// The program's exit code once it has ended (`None` for a signal).
    pub fn exit_code(&mut self) -> Option<i32> {
        let Some((pid, _)) = self.live else {
            return self.first.wait().ok().and_then(|s| s.code());
        };
        // The snapshot that started it says, on its connection.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if let Some(code) = self.exits.lock().ok().and_then(|e| e.get(&pid).copied()) {
                return code;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        None
    }

    /// Ends the program.
    pub fn stop(&mut self) {
        if let Some((pid, s)) = self.live.take() {
            let _ = self.snapshots[s]
                .agent
                .request(&format!("kill {pid}"), None);
        }
        let _ = self.first.kill();
        let _ = self.first.wait();
    }

    /// Copies the stopped program (`POST /snapshot`): the snapshot's id,
    /// from 1. Errors carry an HTTP status: 409 when the program can't be
    /// copied now (more than one thread, or one in a system call).
    pub fn snapshot(&mut self) -> Result<usize, (u16, String)> {
        if !self.opts.inspect {
            return Err((500, "this build can't take snapshots".into()));
        }
        let paused = self.agent.request("pause", None).map_err(|e| (500, e))?;
        let r = if paused == "stopped" {
            self.take_snapshot()
        } else {
            Err((409, "a thread is in a system call; try again".to_string()))
        };
        let _ = self.agent.request("resume", None);
        r
    }

    fn take_snapshot(&mut self) -> Result<usize, (u16, String)> {
        let pid: u32 = match self.agent.request("snapshot", None) {
            Ok(a) => a
                .trim()
                .parse()
                .map_err(|_| (500, format!("unexpected answer: {a}")))?,
            Err(e) => {
                return Err(match e.strip_prefix("threads ") {
                    Some(why) => (409, format!("{why}; snapshots need one thread")),
                    None => (500, e),
                });
            }
        };
        let stream =
            accept(&self.listener, Duration::from_secs(10), || None).map_err(|e| (500, e))?;
        let mut agent = Agent::new(
            stream,
            Arc::new(|| {}),
            Arc::clone(&self.exits),
            Arc::clone(&self.positions),
        )
        .map_err(|e| (500, e))?;
        let got = agent.hello("snapshot").map_err(|e| (500, e))?;
        if got != pid {
            return Err((500, format!("snapshot {got} connected instead of {pid}")));
        }
        self.snapshots.push(Snapshot {
            agent,
            patches: self.loaded.len(),
            loader: self.loader.clone(),
        });
        Ok(self.snapshots.len())
    }

    /// Makes snapshot `id` the program (`POST /rollback`), running the code
    /// as it is now; `alive`: the program hasn't ended, so its files go to
    /// the copy. False if there's no such snapshot. An error means the
    /// program has to restart.
    pub fn rollback(&mut self, id: usize, alive: bool) -> Result<bool, String> {
        if id == 0 || id > self.snapshots.len() {
            return Ok(false);
        }
        if self.broken {
            return Err("an earlier patch failed".into());
        }
        let r = self.roll_back(id - 1, alive);
        if r.is_err() {
            self.broken = true;
        }
        r.map(|_| true)
    }

    fn roll_back(&mut self, s: usize, alive: bool) -> Result<(), String> {
        let files = socket_path("h");
        let activate = if alive {
            format!("activate {}", files.display())
        } else {
            "activate".to_string()
        };
        let reply = self.snapshots[s].agent.request(&activate, None)?;
        let pid: u32 = reply
            .trim()
            .parse()
            .map_err(|_| format!("unexpected answer: {reply}"))?;
        if alive {
            let _ = self.agent.request("pause", None);
            self.agent.retired.store(true, Ordering::SeqCst);
            // The program sends its files to the copy and ends.
            if let Err(e) = self
                .agent
                .request(&format!("handoff {}", files.display()), None)
            {
                let _ = std::fs::remove_file(&files);
                let _ = self.snapshots[s]
                    .agent
                    .request(&format!("kill {pid}"), None);
                self.agent.retired.store(false, Ordering::SeqCst);
                let _ = self.agent.request("resume", None);
                return Err(format!("the program couldn't hand over its files: {e}"));
            }
        }
        let _ = std::fs::remove_file(&files);
        let stream = accept(&self.listener, Duration::from_secs(10), || None);
        let mut agent = match stream.and_then(|st| {
            Agent::new(
                st,
                Arc::clone(&self.ended),
                Arc::clone(&self.exits),
                Arc::clone(&self.positions),
            )
        }) {
            Ok(a) => a,
            Err(e) => {
                let _ = self.snapshots[s]
                    .agent
                    .request(&format!("kill {pid}"), None);
                return Err(e);
            }
        };
        let got = agent.hello("live")?;
        if got != pid {
            return Err(format!("process {got} connected instead of {pid}"));
        }
        if self.live.is_none() {
            // It handed over its files and ended (or had ended).
            let _ = self.first.wait();
        }
        self.agent = agent;
        self.live = Some((pid, s));
        self.frames.clear();
        // The code as it is now: the patches loaded since the snapshot.
        self.loader = self.snapshots[s].loader.clone();
        let since = self.loaded[self.snapshots[s].patches..].to_vec();
        for l in since {
            match l {
                Loaded::Memory(obj) => self.load_in_memory(&obj)?,
                Loaded::Library(lib) => self.load(&lib)?,
            }
        }
        if self.swaps > 0 {
            self.request(&format!("swaps {}", self.swaps), None)?;
        }
        if self.diagnostics != rain_diagnostics::render::NO_DIAGNOSTICS {
            let d = std::mem::take(&mut self.diagnostics);
            self.request(&format!("diagnostics {}", d.len()), Some(d.as_bytes()))?;
            self.diagnostics = d;
        }
        self.agent.request("resume", None).map(|_| ())
    }

    /// Merges `new` into the running program and loads the changed code
    /// into it as a patch. An error means the program has to restart.
    pub fn swap(
        &mut self,
        new: &rain_mir::Program,
        map: &SourceMap,
    ) -> Result<rain_mir::hotswap::Swap, String> {
        self.swap_with(new, map, None).map(|(s, _)| s)
    }

    /// Whether a failed patch means the program has to restart.
    pub fn broken(&self) -> bool {
        self.broken
    }

    /// [`Running::swap`], and for an eval (`frame`: the function of the
    /// frame it sees, if any) a C entry for its snippet in the patch, whose
    /// address comes back.
    fn swap_with(
        &mut self,
        new: &rain_mir::Program,
        map: &SourceMap,
        eval: Option<Option<FnId>>,
    ) -> Result<(rain_mir::hotswap::Swap, Option<u64>), String> {
        if self.broken {
            return Err("an earlier patch failed".into());
        }
        let swap = crate::timed("merge", || {
            rain_mir::hotswap::merge_indexed(&mut self.mir, &mut self.index, new)
        })?;
        // Functions that moved have their new spans now, and a panic in one
        // is reported where it is.
        crate::timed("positions", || {
            if let Ok(mut p) = self.positions.lock() {
                p.update(&self.mir, map);
            }
        });
        let eval = match eval {
            None => None,
            Some(frame) => match self.eval_fn(new) {
                Some(f) => Some((frame, f)),
                None => {
                    self.broken = true;
                    return Err("the snippet wasn't lowered".into());
                }
            },
        };
        let r = self.patch(swap, map, eval);
        match &r {
            // The patch is in: the code it replaced is no longer needed
            // here.
            Ok((swap, _)) => {
                rain_mir::hotswap::retire_replaced(&mut self.mir, &self.index, swap);
            }
            Err(_) => self.broken = true,
        }
        r
    }

    /// The eval snippet's function in the running program, once `new`
    /// (which holds it) is merged in. Not the last one appended: a snippet
    /// the same as an earlier one (`n`, then `m`, then `n` again) merges
    /// into the earlier one's function and appends nothing.
    fn eval_fn(&self, new: &rain_mir::Program) -> Option<FnId> {
        let i = new
            .funcs
            .iter()
            .rposition(|f| f.name == crate::dev::EVAL_FN)?;
        self.index.func(&rain_mir::hotswap::fn_keys(new)[i])
    }

    /// Builds and loads the patch for a merge.
    fn patch(
        &mut self,
        swap: rain_mir::hotswap::Swap,
        map: &SourceMap,
        eval: Option<(Option<FnId>, FnId)>,
    ) -> Result<(rain_mir::hotswap::Swap, Option<u64>), String> {
        let n = self.patches + 1;
        let tests: BTreeSet<u32> = self.mir.tests.iter().map(|t| t.1.0).collect();
        let mut replaces = BTreeMap::new();
        let mut funcs = Vec::new();
        let mut here = BTreeSet::new();
        for &(id, old) in &swap.appended {
            let f = &self.mir.funcs[id.0 as usize];
            // Neither is in the program's code (`codegen::units`).
            if f.check_only || tests.contains(&id.0) {
                continue;
            }
            let sym = match old {
                // It takes over the old function's slot.
                Some(o) => {
                    let sym = self.mir.funcs[o.0 as usize].symbol.clone();
                    replaces.insert(id.0, sym.clone());
                    sym
                }
                // New to the program: a symbol of its own (a proc's may
                // repeat another's).
                None => {
                    let mut sym = f.symbol.clone();
                    if self.symbols.contains(&sym) {
                        sym = format!("{sym}.p{n}");
                    }
                    self.symbols.insert(sym.clone());
                    sym
                }
            };
            self.mir.funcs[id.0 as usize].symbol = sym.clone();
            // The same generic instance reached twice is defined once.
            if here.insert(sym) {
                funcs.push(id);
            }
        }
        crate::timing_note(&format!(
            "patch {n} holds {} function{}",
            funcs.len(),
            if funcs.len() == 1 { "" } else { "s" }
        ));
        if funcs.is_empty() && eval.is_none() {
            return Ok((swap, None));
        }
        self.patches = n;
        let eval_entry = match eval {
            None => None,
            Some((frame, func)) => {
                let func = func.0 as usize;
                let f = &self.mir.funcs[func];
                // Each parameter is the frame's local of that name (the
                // last, a later binding winning).
                let mut slots = Vec::new();
                if let Some(fid) = frame {
                    let ff = &self.mir.funcs[fid.0 as usize];
                    let listed = codegen::inspect_locals(ff);
                    for l in &f.locals[..f.params] {
                        let k = listed
                            .iter()
                            .rposition(|&i| ff.locals[i].name == l.name)
                            .ok_or_else(|| {
                                format!("the frame has no `{}`", l.name.as_deref().unwrap_or("?"))
                            })?;
                        slots.push(k as u64 + 1);
                    }
                }
                Some(codegen::EvalEntry {
                    name: format!("rain_dev_eval_entry{n}"),
                    func: FnId(func as u32),
                    slots,
                })
            }
        };
        let entry_name = eval_entry.as_ref().map(|e| e.name.clone());
        let unit = codegen::Unit {
            name: format!("<patch {n}>"),
            drop: 0,
            funcs,
            tests: Vec::new(),
            ptr_size: 8,
            dev: true,
            relative_sites: self.opts.relative_sites,
            panic_abort: self.opts.panic_abort,
            inspect: self.opts.inspect,
            eval_entry,
            embeds: false,
            patch: Some(codegen::Patch {
                number: n,
                replaces,
            }),
        };
        let obj = native::patch_object(&self.mir, map, &unit, &self.opts)?;
        if self.loader.is_some() {
            match crate::timed("patch load", || self.load_in_memory(&obj)) {
                Ok(()) => {
                    if self.opts.inspect {
                        self.loaded.push(Loaded::Memory(Rc::new(obj)));
                    }
                    let entry = entry_name.map(|e| {
                        let l = self.loader.as_ref().expect("loaded");
                        l.defined.get(&format!("_{e}")).copied().unwrap_or(0)
                    });
                    return Ok((swap, entry));
                }
                // Linked and loaded the usual way instead, from now on.
                Err(e) => {
                    crate::timing_note(&format!("loading patches with dlopen from now on: {e}"));
                    self.loader = None;
                }
            }
        }
        let lib = self.dir.join(format!("patch-{n}.so"));
        crate::timed("patch link", || {
            native::link_patch(&obj, &self.exe, &lib, &self.opts)
        })?;
        crate::timed("patch load", || self.load(&lib))?;
        if self.opts.inspect {
            self.loaded.push(Loaded::Library(lib));
        }
        let entry = match entry_name {
            Some(e) => {
                let a = self.request(&format!("sym\n{e}\n"), None)?;
                Some(a.trim().parse::<u64>().unwrap_or(0))
            }
            None => None,
        };
        Ok((swap, entry))
    }

    /// The locals an eval may take from frame `frame` (an id from the last
    /// inspect): their names and types as Rain code. `None` if there's no
    /// such frame.
    pub fn frame_locals(&mut self, frame: usize) -> Option<Vec<(String, String)>> {
        let fr = *self.frames.get(frame)?;
        let f = self.mir.funcs.get(fr.func.0 as usize)?;
        let mut out: Vec<(String, String)> = Vec::new();
        for i in codegen::inspect_locals(f) {
            let d = &f.locals[i];
            let (Some(name), Some(ty)) = (
                &d.name,
                crate::native_inspect::type_syntax(&self.mir, &d.ty),
            ) else {
                continue;
            };
            if name == "self" {
                continue;
            }
            out.retain(|(n, _)| n != name);
            out.push((name.clone(), ty));
        }
        Some(out)
    }

    /// Runs an eval snippet (`new` holds it, checked like an edit) with
    /// frame `frame`'s locals, while the program is stopped. The value its
    /// last line shows and its type; `Err(Ok(raw))` for a panic's raw
    /// report (`RAIN_PANIC_RAW`); `Err(Err(why))` when it can't run.
    #[allow(clippy::type_complexity)]
    pub fn eval(
        &mut self,
        new: &rain_mir::Program,
        map: &SourceMap,
        frame: Option<usize>,
    ) -> Result<Option<(String, String)>, Result<String, String>> {
        let fr = match frame {
            Some(k) => Some(
                *self
                    .frames
                    .get(k)
                    .ok_or(Err(format!("there's no frame {k}")))?,
            ),
            None => None,
        };
        self.agent.request("pause", None).map_err(Err)?;
        let result = self.eval_stopped(new, map, fr);
        let _ = self.agent.request("resume", None);
        result
    }

    #[allow(clippy::type_complexity)]
    fn eval_stopped(
        &mut self,
        new: &rain_mir::Program,
        map: &SourceMap,
        fr: Option<crate::native_inspect::Frame>,
    ) -> Result<Option<(String, String)>, Result<String, String>> {
        // The frame must still be running.
        if let Some(f) = fr {
            let Running { agent, .. } = self;
            let fibers =
                crate::native_inspect::parse_fibers(&agent.request("fibers", None).map_err(Err)?);
            let mut read = |addr: u64, len: usize| agent.read(addr, len);
            if !crate::native_inspect::frame_alive(&fibers, &mut read, f.table).map_err(Err)? {
                return Err(Err("that frame has returned; inspect again".into()));
            }
        }
        let (_, entry) = self
            .swap_with(new, map, Some(fr.map(|f| f.func)))
            .map_err(Err)?;
        let entry = entry
            .filter(|&e| e != 0)
            .ok_or(Err("the snippet's entry wasn't found".to_string()))?;
        // The type `rain_dev_see` shows.
        let eval = self
            .eval_fn(new)
            .ok_or(Err("the snippet wasn't lowered".to_string()))?
            .0 as usize;
        let seen_ty = rain_mir::hotswap::callees_of(&self.mir.funcs[eval])
            .into_iter()
            .map(|g| &self.mir.funcs[g.0 as usize])
            .find(|g| g.name.starts_with(crate::dev::SEE_FN))
            .and_then(|g| g.locals.first())
            .map(|l| l.ty.clone());
        let table = fr.map_or(0, |f| f.table);
        let Running { agent, mir, .. } = self;
        agent.send(&format!("eval {entry} {table}")).map_err(Err)?;
        let mut shown = None;
        loop {
            let a = agent.recv().map_err(Err)?;
            if let Some(at) = a.strip_prefix("seen ") {
                if let (Ok(at), Some(ty)) = (at.parse::<u64>(), &seen_ty) {
                    let mut read = |addr: u64, len: usize| agent.read(addr, len);
                    let v =
                        crate::native_inspect::render(mir, &mut read, at, ty, 0).map_err(Err)?;
                    let t =
                        crate::native_inspect::type_syntax(mir, ty).unwrap_or_else(|| "?".into());
                    shown = Some((v, t));
                }
                agent.send("done").map_err(Err)?;
            } else if a == "ok" {
                return Ok(shown);
            } else if let Some(hex) = a.strip_prefix("panic ") {
                let bytes: Vec<u8> = (0..hex.len() / 2)
                    .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
                    .collect();
                return Err(Ok(String::from_utf8_lossy(&bytes).into_owned()));
            } else {
                return Err(Err(a.strip_prefix("error ").unwrap_or(&a).to_string()));
            }
        }
    }

    /// Tells the program a swap of edited code is finished, for
    /// `Os.dev_swaps` (not sent for an eval's code).
    pub fn swapped(&mut self) -> Result<(), String> {
        self.swaps += 1;
        self.request(&format!("swaps {}", self.swaps), None)
            .map(|_| ())
    }

    /// Gives the program `rain dev`'s latest check, as JSON, for
    /// `Os.dev_diagnostics`, if it doesn't have it yet.
    pub fn tell_diagnostics(&mut self, json: &str) -> Result<(), String> {
        if self.diagnostics == json {
            return Ok(());
        }
        self.request(
            &format!("diagnostics {}", json.len()),
            Some(json.as_bytes()),
        )?;
        json.clone_into(&mut self.diagnostics);
        Ok(())
    }

    /// Asks the program to `dlopen` a patch and waits for its answer.
    fn load(&mut self, lib: &Path) -> Result<(), String> {
        let path = lib
            .to_str()
            .ok_or_else(|| format!("{} isn't valid UTF-8", lib.display()))?;
        self.request(&format!("load {path}"), None)
            .map(|_| ())
            .map_err(|e| format!("the program couldn't load the new code: {e}"))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
        // Their connections close: each waiting copy ends.
        self.snapshots.clear();
        let _ = std::fs::remove_file(&self.sock);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
