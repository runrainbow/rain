//! The folders tests work in, under Cargo's `target/tmp`: a test that
//! passes takes its folders with it (its programs were 3.5 GB a run), one
//! that fails leaves them to look at. `RAIN_KEEP_TEST_FILES=1` keeps all.

#![allow(dead_code)] // Each test file uses some of it.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Once;

/// What this test made. Each test runs on a thread of its own, which
/// libtest waits for, so this is dropped when the test ends, after the
/// test's own values (a server it stops, say).
struct Made {
    folders: RefCell<Vec<PathBuf>>,
    failed: Cell<bool>,
}

thread_local! {
    static MADE: Made = const {
        Made {
            folders: RefCell::new(Vec::new()),
            failed: Cell::new(false),
        }
    };
}

impl Drop for Made {
    fn drop(&mut self) {
        if self.failed.get() || keep() {
            return;
        }
        for folder in self.folders.borrow().iter() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

fn keep() -> bool {
    std::env::var_os("RAIN_KEEP_TEST_FILES").is_some_and(|v| v == "1")
}

/// Where the tests' folders go.
pub fn root() -> &'static Path {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
}

/// The folder `name` (`native/hello`) of the test that asks, without what
/// an earlier run left there; it isn't made. Asked for on the test's own
/// thread: another thread's folders go when that thread ends.
pub fn fresh(name: impl AsRef<Path>) -> PathBuf {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        // libtest catches a test's panic before the thread ends, so the
        // panic itself says that the test failed.
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = MADE.try_with(|m| m.failed.set(true));
            before(info);
        }));
    });
    let folder = shared(name);
    MADE.with(|m| m.folders.borrow_mut().push(folder.clone()));
    folder
}

/// The folder `name` for what several tests use (a program built once): it
/// stays when they end, and the next run replaces it.
pub fn shared(name: impl AsRef<Path>) -> PathBuf {
    let folder = root().join(name);
    assert!(folder != root() && folder.starts_with(root()));
    let _ = std::fs::remove_dir_all(&folder);
    folder
}

/// A port on 127.0.0.1 for a program a test starts. It's below the range
/// systems hand out by themselves (from 32768 on Linux, 49152 on macOS),
/// so no other connection takes it before the program listens, as happened
/// with one asked of the system and let go; tests count up from a place
/// of their process's own.
pub fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let start = std::process::id().wrapping_mul(97);
    for _ in 0..1000 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let port = 20_000 + (start.wrapping_add(n) % 12_000) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port from 20000 to 32000");
}
