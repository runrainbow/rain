//! `rain.lock` and git dependencies (SPEC §15, decided for M11).
//!
//! A git dependency is fetched with the system `git` into the cache
//! directory (`$RAIN_CACHE_DIR/git/`): one clone per repository, and one
//! checkout per commit. `rain.lock`, next to the main drop's `rain.yml`,
//! records each dependency's source: for a git one, the URL, its pin, the
//! commit and a SHA-256 of its files, so a build uses exactly what was
//! locked; for a path one, the path. Loading a drop writes the lockfile
//! when it changes; `rain update` resolves git dependencies again.
//!
//! Offline (`RAIN_OFFLINE=1` or `--offline`, see [`offline`]) only what
//! `rain.lock` and the cache already hold is used: git never reaches
//! another repository, and a dependency that isn't cached is an error
//! (`rain mcp` without `--allow-writes` runs its commands so).

use crate::manifest::GitPin;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

/// The environment variable that turns network access off.
pub const OFFLINE_VAR: &str = "RAIN_OFFLINE";

/// `--offline` was given to this command.
static OFFLINE_FLAG: AtomicBool = AtomicBool::new(false);

/// Turns network access off for this process (`--offline`). Commands it
/// runs that are `rain` itself get `RAIN_OFFLINE=1` from their callers.
pub fn set_offline() {
    OFFLINE_FLAG.store(true, Ordering::Relaxed);
}

/// Whether git dependencies may only come from `rain.lock` and the cache:
/// `--offline`, or `RAIN_OFFLINE` set to anything but empty or `0` (so a
/// `true` or `yes` meant as on isn't read as off).
pub fn offline() -> bool {
    OFFLINE_FLAG.load(Ordering::Relaxed)
        || std::env::var_os(OFFLINE_VAR).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Why a git dependency couldn't be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// It needs the network, and [`offline`] is on.
    Offline(String),
    /// The checked-out files don't hash to what `rain.lock` says.
    Mismatch(String),
    /// Anything else (git failed, a bad URL or pin, no such tag).
    Failed(String),
}

impl GitError {
    /// The message.
    pub fn message(&self) -> &str {
        match self {
            GitError::Offline(m) | GitError::Mismatch(m) | GitError::Failed(m) => m,
        }
    }
}

impl From<String> for GitError {
    fn from(m: String) -> Self {
        GitError::Failed(m)
    }
}

/// One dependency in `rain.lock`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    /// A git dependency's repository.
    pub git: Option<String>,
    /// Its pin as written in `rain.yml` (`tag v1.2.0`, `branch main`,
    /// `rev 3f2c9a1`), or none for the default branch.
    pub pin: Option<String>,
    /// The commit it resolved to.
    pub commit: Option<String>,
    /// SHA-256 of its files (see [`tree_hash`]).
    pub sha256: Option<String>,
    /// A path dependency's directory, as written.
    pub path: Option<String>,
}

/// The lockfile as loaded, what this load used of it, and whether it must
/// be written back.
#[derive(Debug, Default)]
pub struct Lock {
    /// Where `rain.lock` lives.
    pub file: PathBuf,
    /// Entries by dependency name.
    pub entries: BTreeMap<String, Entry>,
    /// Names this load resolved.
    pub used: BTreeSet<String>,
    /// Something changed.
    pub dirty: bool,
    /// Resolve git dependencies again, ignoring locked commits (`rain
    /// update`); `None` means all, else these names.
    pub update: Option<Option<BTreeSet<String>>>,
}

/// A pin as `rain.lock` writes it.
pub fn pin_text(pin: &Option<GitPin>) -> Option<String> {
    pin.as_ref().map(|p| match p {
        GitPin::Rev(r) => format!("rev {r}"),
        GitPin::Tag(t) => format!("tag {t}"),
        GitPin::Branch(b) => format!("branch {b}"),
    })
}

impl Lock {
    /// Reads `rain.lock` in `root` (an absent file is an empty lock).
    pub fn read(root: &Path) -> Result<Lock, String> {
        let file = root.join("rain.lock");
        let mut lock = Lock {
            file: file.clone(),
            ..Lock::default()
        };
        let Ok(text) = std::fs::read_to_string(&file) else {
            return Ok(lock);
        };
        let node = crate::yaml::parse(rain_diagnostics::FileId(0), &text)
            .map_err(|d| format!("`{}` isn't valid: {}", file.display(), d.message))?;
        let crate::yaml::Value::Map(deps) = node.value else {
            if matches!(node.value, crate::yaml::Value::Null) {
                return Ok(lock);
            }
            return Err(format!(
                "`{}` must be a mapping of dependencies",
                file.display()
            ));
        };
        for d in deps {
            let mut e = Entry::default();
            if let crate::yaml::Value::Map(fields) = d.value.value {
                for f in fields {
                    let v = match f.value.value {
                        crate::yaml::Value::Scalar(s) => Some(s),
                        _ => None,
                    };
                    match f.key.as_str() {
                        "git" => e.git = v,
                        "pin" => e.pin = v,
                        "commit" => e.commit = v,
                        "sha256" => e.sha256 = v,
                        "path" => e.path = v,
                        _ => {}
                    }
                }
            }
            lock.entries.insert(d.key, e);
        }
        Ok(lock)
    }

    /// The lockfile's text: dependencies by name.
    pub fn text(&self) -> String {
        let mut out = String::from(
            "# rain.lock: the exact sources of this drop's dependencies, written by\n# rain. Commit it; `rain update` resolves git dependencies again.\n",
        );
        for (name, e) in &self.entries {
            out.push_str(&format!("{name}:\n"));
            for (k, v) in [
                ("path", &e.path),
                ("git", &e.git),
                ("pin", &e.pin),
                ("commit", &e.commit),
                ("sha256", &e.sha256),
            ] {
                if let Some(v) = v {
                    out.push_str(&format!("  {k}: {}\n", quote(v)));
                }
            }
        }
        out
    }

    /// Drops entries this load didn't use, and writes the file if anything
    /// changed.
    pub fn finish(&mut self) -> std::io::Result<bool> {
        let before = self.entries.len();
        let used = self.used.clone();
        self.entries.retain(|k, _| used.contains(k));
        if self.entries.len() != before {
            self.dirty = true;
        }
        if !self.dirty {
            return Ok(false);
        }
        std::fs::write(&self.file, self.text())?;
        self.dirty = false;
        Ok(true)
    }

    /// Records a path dependency that the drop in `from` names as `path`
    /// (relative to `from`, as that drop's `rain.yml` writes it). The lock
    /// lives with the main drop, so the path is recorded as the main
    /// drop's folder reaches it (see [`rebase`]): a dependency that
    /// another dependency requires is written as the main drop would
    /// name it, not with the other drop's relative path, which made the
    /// entry change with whichever drop's `require` was resolved last.
    ///
    /// A drop inside a git dependency's checkout gets no entry: that
    /// dependency's commit and hash cover its files, and the checkout is in
    /// this computer's cache, a path that's wrong on any other.
    pub fn path_dep(&mut self, name: &str, path: &str, from: &Path) {
        if in_checkout(&from.join(path)) {
            return;
        }
        self.used.insert(name.to_string());
        let here = self.file.parent().unwrap_or(Path::new(""));
        let e = Entry {
            path: Some(rebase(path, from, here)),
            ..Entry::default()
        };
        if self.entries.get(name) != Some(&e) {
            self.entries.insert(name.to_string(), e);
            self.dirty = true;
        }
    }

    /// The checkout of a git dependency: the locked commit when the lock
    /// matches `url` and `pin` (and no update was asked for), else the
    /// commit the pin resolves to now, recorded in the lock.
    pub fn git_dep(
        &mut self,
        name: &str,
        url: &str,
        pin: &Option<GitPin>,
    ) -> Result<PathBuf, GitError> {
        self.used.insert(name.to_string());
        check_source(url, pin)?;
        let pin_s = pin_text(pin);
        let updating = match &self.update {
            Some(None) => true,
            Some(Some(names)) => names.contains(name),
            None => false,
        };
        let locked = self
            .entries
            .get(name)
            .filter(|e| !updating && e.git.as_deref() == Some(url) && e.pin == pin_s)
            .cloned();
        let repo = repo_dir(name, url);
        if let Some(e) = locked
            && let (Some(commit), Some(sum)) = (&e.commit, &e.sha256)
        {
            // It reaches git's command line and the cache's paths.
            if !is_commit_id(commit) {
                return Err(GitError::Failed(format!(
                    "rain.lock's commit for `{name}` isn't a commit id: `{commit}`"
                )));
            }
            let mut dir = checkout(&repo, url, name, commit)?;
            let mut actual = tree_hash(&dir);
            if &actual != sum {
                // The cached files may have been changed: check out again.
                let _ = std::fs::remove_dir_all(&dir);
                dir = checkout(&repo, url, name, commit)?;
                actual = tree_hash(&dir);
            }
            if &actual != sum {
                return Err(GitError::Mismatch(format!(
                    "`{name}` at commit {} doesn't match rain.lock: its files hash to {actual}, not {sum}",
                    short(commit)
                )));
            }
            return Ok(dir);
        }
        if offline() {
            // Not even a cached clone is used to resolve the pin: what it
            // has may be old, and rain.lock would record that.
            return Err(GitError::Offline(format!(
                "`{name}` isn't locked in rain.lock{}, and {OFFLINE_VAR} is set, so rain won't fetch it from {url}",
                if updating {
                    " for this update"
                } else {
                    " (or rain.yml's source for it changed since)"
                }
            )));
        }
        fetch(&repo, url)?;
        let commit = resolve(&repo, pin)?;
        if !is_commit_id(&commit) {
            return Err(GitError::Failed(format!(
                "git resolved `{name}` to `{commit}`, which isn't a commit id"
            )));
        }
        // Fresh files for what gets locked.
        let _ = std::fs::remove_dir_all(checkout_dir(name, &commit));
        let dir = checkout(&repo, url, name, &commit)?;
        let e = Entry {
            git: Some(url.to_string()),
            pin: pin_s,
            commit: Some(commit),
            sha256: Some(tree_hash(&dir)),
            path: None,
        };
        if self.entries.get(name) != Some(&e) {
            self.entries.insert(name.to_string(), e);
            self.dirty = true;
        }
        Ok(dir)
    }
}

/// Whether `path` is in a git dependency's checkout, by its text.
fn in_checkout(path: &Path) -> bool {
    let abs = |p: &Path| {
        crate::drop::normalize(&std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
    };
    abs(path).starts_with(abs(&git_root().join("checkouts")))
}

/// `path`, written relative to the folder `from`, as the folder `here`
/// reaches it. Kept as written when `from` is `here` or `path` is
/// absolute; otherwise worked out lexically, without following symlinks,
/// as `rain.yml`'s own paths are written: `rebase("../../c", "shop/objects",
/// ".")` is `../c`. Uses `/` and never an absolute path, so the lock reads
/// the same on every machine.
pub fn rebase(path: &str, from: &Path, here: &Path) -> String {
    use std::path::Component;
    let abs = |p: &Path| {
        let p = if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        };
        crate::drop::normalize(&std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
    };
    let (from, here) = (abs(from), abs(here));
    if from == here || Path::new(path).is_absolute() {
        return path.to_string();
    }
    let target = crate::drop::normalize(&from.join(path));
    let t: Vec<Component> = target.components().collect();
    let h: Vec<Component> = here.components().collect();
    let common = t.iter().zip(&h).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); h.len() - common];
    parts.extend(
        t[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        return ".".to_string();
    }
    parts.join("/")
}

fn quote(v: &str) -> String {
    if v.chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@+".contains(c))
        && !v.is_empty()
    {
        v.to_string()
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// Where git dependencies are cached.
fn git_root() -> PathBuf {
    crate::native::cache_dir().join("git")
}

/// The clone of a repository: named after the dependency and a hash of
/// its URL.
fn repo_dir(name: &str, url: &str) -> PathBuf {
    let h = Sha256::digest(url.as_bytes());
    let tag: String = h.iter().take(6).map(|b| format!("{b:02x}")).collect();
    git_root().join("repos").join(format!("{name}-{tag}"))
}

/// A full commit id: 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
fn is_commit_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A dependency's URL and pin come from a `rain.yml` that may not be the
/// user's own (a dependency's dependencies), and reach git's command line:
/// nothing that git would read as an option, and no transports that run
/// commands (`ext::`, `fd::`). Security review 2026-10-30.
fn check_source(url: &str, pin: &Option<GitPin>) -> Result<(), String> {
    let bad = |s: &str| s.is_empty() || s.starts_with('-') || s.chars().any(|c| c.is_control());
    if bad(url) {
        return Err(format!("`{url}` isn't a repository URL"));
    }
    // `<transport>::<address>` hands the URL to a remote helper.
    let helper = url.split_once("::").is_some_and(|(t, _)| {
        !t.is_empty()
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    if helper {
        return Err(format!(
            "`{url}` uses a git transport that runs commands; use https, ssh, git or file URLs"
        ));
    }
    let pin_ok = |s: &str| {
        !bad(s)
            && !s.contains("..")
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./+@".contains(c))
    };
    match pin {
        Some(GitPin::Rev(v) | GitPin::Tag(v) | GitPin::Branch(v)) if !pin_ok(v) => {
            Err(format!("`{v}` isn't a git revision, tag or branch name"))
        }
        _ => Ok(()),
    }
}

/// Runs `git` with `args`; its stdout, or an error with what it printed.
/// Transports that run commands are off whatever git's own settings say.
fn git(args: &[&str], dir: Option<&Path>) -> Result<String, String> {
    let mut c = Command::new("git");
    c.args([
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "protocol.fd.allow=never",
    ]);
    if let Some(d) = dir {
        c.arg("-C").arg(d);
    }
    c.args(args);
    c.env("GIT_TERMINAL_PROMPT", "0");
    // Offline, git only copies from the cache's own clones (a path, which
    // is the file transport); nothing above lets it fetch, and this keeps
    // it so if something ever did.
    c.env(
        "GIT_ALLOW_PROTOCOL",
        if offline() {
            "file"
        } else {
            "https:http:ssh:git:file"
        },
    );
    // A dependency's `.gitattributes` can route files through git-lfs (when
    // it's installed and set up globally), whose `.lfsconfig` in the same
    // repository then picks the server it downloads from; Rain needs only
    // the files as committed (memory-safety review).
    c.env("GIT_LFS_SKIP_SMUDGE", "1");
    let out = c
        .output()
        .map_err(|e| format!("can't run git ({e}); install git to use git dependencies"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git {} failed: {err}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Clones the repository, or fetches what's new. The only place git
/// reaches another repository; refused when [`offline`].
fn fetch(repo: &Path, url: &str) -> Result<(), GitError> {
    if offline() {
        return Err(GitError::Offline(format!(
            "{url} isn't in the cache, and {OFFLINE_VAR} is set, so rain won't fetch it"
        )));
    }
    if repo.join("HEAD").is_file() || repo.join(".git").exists() {
        git(&["fetch", "--quiet", "--prune", "origin"], Some(repo))?;
        return Ok(());
    }
    if let Some(parent) = repo.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("can't create {}: {e}", parent.display()))?;
    }
    let target = repo.to_string_lossy().into_owned();
    // A mirror keeps every branch and tag under its own name.
    git(&["clone", "--quiet", "--mirror", "--", url, &target], None)?;
    Ok(())
}

/// The commit a pin names (the default branch when there's none).
fn resolve(repo: &Path, pin: &Option<GitPin>) -> Result<String, String> {
    let spec = match pin {
        Some(GitPin::Rev(r)) => format!("{r}^{{commit}}"),
        Some(GitPin::Tag(t)) => format!("refs/tags/{t}^{{commit}}"),
        Some(GitPin::Branch(b)) => format!("refs/heads/{b}^{{commit}}"),
        None => "HEAD^{commit}".to_string(),
    };
    git(&["rev-parse", "--verify", "--quiet", &spec], Some(repo)).map_err(|_| match pin {
        Some(GitPin::Rev(r)) => format!("no commit `{r}` in the repository"),
        Some(GitPin::Tag(t)) => format!("no tag `{t}` in the repository"),
        Some(GitPin::Branch(b)) => format!("no branch `{b}` in the repository"),
        None => "the repository has no default branch".to_string(),
    })
}

/// The files of `commit`, checked out once into the cache.
fn checkout_dir(name: &str, commit: &str) -> PathBuf {
    git_root()
        .join("checkouts")
        .join(format!("{name}-{}", short(commit)))
}

/// Uses only the clone in the cache when [`offline`]: a clone that's
/// missing, or lacks the commit, is [`GitError::Offline`].
fn checkout(repo: &Path, url: &str, name: &str, commit: &str) -> Result<PathBuf, GitError> {
    let dir = checkout_dir(name, commit);
    if dir.join("rain.yml").is_file() {
        crate::cache::used(&dir);
        return Ok(dir);
    }
    let cached = repo.exists()
        && git(
            &["cat-file", "-e", &format!("{commit}^{{commit}}")],
            Some(repo),
        )
        .is_ok();
    if !cached {
        if offline() {
            return Err(GitError::Offline(format!(
                "`{name}` at commit {} (locked in rain.lock) isn't in the cache, and {OFFLINE_VAR} is set, so rain won't fetch it from {url}",
                short(commit)
            )));
        }
        fetch(repo, url)?;
    }
    let _ = std::fs::remove_dir_all(&dir);
    let tmp = dir.with_extension("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    let src = repo.to_string_lossy().into_owned();
    let t = tmp.to_string_lossy().into_owned();
    git(&["clone", "--quiet", "--no-checkout", "--", &src, &t], None)?;
    git(&["checkout", "--quiet", "--detach", commit], Some(&tmp))?;
    let _ = std::fs::remove_dir_all(tmp.join(".git"));
    std::fs::rename(&tmp, &dir).map_err(|e| format!("can't move the checkout into place: {e}"))?;
    if !dir.join("rain.yml").is_file() {
        return Err(GitError::Failed(format!(
            "commit {} of {url} has no rain.yml at its root",
            short(commit)
        )));
    }
    Ok(dir)
}

/// SHA-256 over every file under `dir` (sorted by path, `.git` left out):
/// each path, its length and its bytes. A symlink is hashed as its target's
/// text (marked as a link), never followed, so a folder outside the
/// checkout can't stand in for one inside it; a file that can't be read
/// makes the hash one no lock can hold (security review 2026-10-30).
pub fn tree_hash(dir: &Path) -> String {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            let is_dir = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir());
            if is_dir {
                walk(base, &p, out);
            } else if let Ok(rel) = p.strip_prefix(base) {
                out.push(rel.to_path_buf());
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files);
    files.sort();
    let mut h = Sha256::new();
    for f in files {
        let path = dir.join(&f);
        let link = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
        let bytes = if link {
            let target = std::fs::read_link(&path).unwrap_or_default();
            let mut b = b"symlink\0".to_vec();
            b.extend_from_slice(target.to_string_lossy().as_bytes());
            b
        } else {
            match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => return "unreadable".to_string(),
            }
        };
        let rel = f.to_string_lossy().replace('\\', "/");
        h.update(rel.as_bytes());
        h.update([0]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(&bytes);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security review 2026-10-30: what reaches git's command line.
    #[test]
    fn git_sources_that_could_be_options_or_commands_are_refused() {
        for url in [
            "--upload-pack=touch /tmp/x",
            "-u",
            "ext::sh -c touch% /tmp/x",
            "fd::3",
            "testgit::/tmp/x",
            "https://x\n",
        ] {
            assert!(check_source(url, &None).is_err(), "{url}");
        }
        for url in [
            "https://example.com/x.git",
            "file:///tmp/repo",
            "git@github.com:a/b.git",
            "ssh://[::1]/repo",
        ] {
            assert!(check_source(url, &None).is_ok(), "{url}");
        }
        let url = "https://example.com/x";
        for bad in ["--output=/tmp/x", "a..b", "v1 2", ""] {
            assert!(
                check_source(url, &Some(GitPin::Tag(bad.into()))).is_err(),
                "{bad}"
            );
            assert!(
                check_source(url, &Some(GitPin::Rev(bad.into()))).is_err(),
                "{bad}"
            );
        }
        assert!(check_source(url, &Some(GitPin::Tag("v1.2.0".into()))).is_ok());
        assert!(check_source(url, &Some(GitPin::Branch("feature/x".into()))).is_ok());
        assert!(is_commit_id(&"a".repeat(40)));
        assert!(!is_commit_id("--help"));
        assert!(!is_commit_id(&"A".repeat(40)));
        assert!(!is_commit_id("../../x"));
    }

    /// A symlink is hashed as a link, not as what it points at.
    #[test]
    fn tree_hash_does_not_follow_symlinks() {
        let base = std::env::temp_dir().join(format!("rain_tree_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b, out) = (base.join("a"), base.join("b"), base.join("out"));
        for d in [&a, &b, &out] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(out.join("f.txt"), "outside").unwrap();
        std::fs::create_dir_all(a.join("d")).unwrap();
        std::fs::write(a.join("d/f.txt"), "outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&out, b.join("d")).unwrap();
        #[cfg(unix)]
        assert_ne!(tree_hash(&a), tree_hash(&b));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rebase_makes_paths_relative_to_the_lock() {
        let r = |p: &str, from: &str, here: &str| rebase(p, Path::new(from), Path::new(here));
        // The main drop's own paths stay as written.
        assert_eq!(r("../reflect", "/p/shop", "/p/shop"), "../reflect");
        assert_eq!(r("./x/", "/p/app", "/p/app/"), "./x/");
        // Another drop's, as the main drop reaches them.
        assert_eq!(
            r("../../contract-rain", "/p/shop-app/objects", "/p/shop"),
            "../contract-rain"
        );
        assert_eq!(r("../c", "/p/app/vendor/b", "/p/app"), "vendor/c");
        assert_eq!(r("..", "/p/app/vendor/b", "/p/app"), "vendor");
        assert_eq!(r("../..", "/p/app/b", "/p/app"), "..");
        assert_eq!(r("../app", "/p/b", "/p/app"), ".");
        // Relative folders are taken from the current directory.
        assert_eq!(r("../../contract", "../shop/objects", ""), "../contract");
        // An absolute path stays.
        assert_eq!(r("/opt/c", "/p/shop-app/objects", "/p/app"), "/opt/c");
    }

    #[test]
    fn round_trips_text() {
        let mut l = Lock::default();
        l.entries.insert(
            "http_client".into(),
            Entry {
                git: Some("https://example.com/x y".into()),
                pin: Some("tag v1.2.0".into()),
                commit: Some("abc".into()),
                sha256: Some("def".into()),
                path: None,
            },
        );
        l.entries.insert(
            "json_parser".into(),
            Entry {
                path: Some("../json_parser".into()),
                ..Entry::default()
            },
        );
        let text = l.text();
        let dir = std::env::temp_dir().join(format!("rain_lock_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rain.lock"), &text).unwrap();
        let back = Lock::read(&dir).unwrap();
        assert_eq!(back.entries, l.entries);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
