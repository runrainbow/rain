//! The HTTP side of `rain dev --api` (SPEC §16, decided for M10): JSON over
//! HTTP on `127.0.0.1` at a port the system picks.
//!
//! Every request must send `Authorization: Bearer <token>`, where the token
//! is random and written, with the port and this process's id, to
//! `.rain/dev-api.json` next to the program (readable only by its owner).
//! The file stays when `rain dev` is stopped, so readers check that the
//! process it names is still there and theirs before sending the token
//! (after it ends, anyone can take the port). A request carrying an
//! `Origin` header comes from a web page and is refused, so a page can't
//! drive the program even if it guesses the port, and so is one whose
//! `Host` isn't `127.0.0.1:PORT` or `localhost:PORT` (a page on a name that
//! was made to resolve to 127.0.0.1, DNS rebinding). Request lines and
//! headers are bounded before the token is checked, and so is the number of
//! connections at once (security review 2026-10-30).
//!
//! Each request is handed to the thread running the program, which stops
//! the program, answers, and lets it go on.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

/// A request for the program's thread.
pub struct Request {
    /// `GET` or `POST`.
    pub method: String,
    /// `/inspect`, `/eval`, `/snapshot`, `/rollback`.
    pub path: String,
    /// The JSON body, or `null`.
    pub body: serde_json::Value,
    /// Where the answer goes: an HTTP status and a JSON body.
    pub reply: Sender<(u16, serde_json::Value)>,
}

/// Where the API listens, once started.
pub struct Api {
    /// The port on 127.0.0.1.
    pub port: u16,
    /// The file holding the port and token.
    pub file: PathBuf,
}

/// Random bytes from the system as hex, for the token. There's no weaker
/// fallback: without randomness the API doesn't start.
fn token() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether two strings are equal, in time that doesn't depend on where they
/// differ.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// `.rain`, made if missing: a real folder (not a symlink) owned by this
/// user that no one else can write to, so the token file can't be put
/// where someone else reads or replaces it (a cloned repository may ship
/// `.rain` as a symlink).
fn private_folder(folder: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::symlink_metadata(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new().mode(0o700).create(folder)?;
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let m = std::fs::symlink_metadata(folder)?;
    let me = crate::sys::current_uid();
    if !m.is_dir() || m.uid() != me || m.mode() & 0o022 != 0 {
        return Err(std::io::Error::other(format!(
            "{} must be a folder of yours that others can't write to (not a symlink)",
            folder.display()
        )));
    }
    Ok(())
}

/// Connections being answered at once, at most [`MAX_CONNECTIONS`].
static OPEN: AtomicUsize = AtomicUsize::new(0);
const MAX_CONNECTIONS: usize = 32;
/// The longest request line or header line, and the most headers.
const MAX_LINE: u64 = 8192;
const MAX_HEADERS: usize = 64;

/// Starts the API for a program in `dir`: requests go to `tx`.
pub fn start(dir: &Path, tx: Sender<crate::dev::Event>) -> std::io::Result<Api> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let token = token()?;
    let folder = dir.join(".rain");
    private_folder(&folder)?;
    let file = folder.join("dev-api.json");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::remove_file(&file);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?;
        writeln!(
            f,
            "{}",
            serde_json::json!({"version": 1, "port": port, "token": token, "pid": std::process::id()})
        )?;
    }
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            if OPEN.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                OPEN.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let tx = tx.clone();
            let token = token.clone();
            std::thread::spawn(move || {
                serve(conn, &token, port, &tx);
                OPEN.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(Api { port, file })
}

/// Answers one HTTP request on `conn`.
fn serve(mut conn: TcpStream, token: &str, port: u16, tx: &Sender<crate::dev::Event>) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(match conn.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    // One line, at most MAX_LINE bytes; `None` for a longer one.
    let read_line = |reader: &mut BufReader<TcpStream>| -> Option<String> {
        let mut line = String::new();
        let n = reader.by_ref().take(MAX_LINE).read_line(&mut line).ok()?;
        (n > 0 && line.ends_with('\n')).then_some(line)
    };
    let Some(line) = read_line(&mut reader) else {
        return;
    };
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut length = 0usize;
    let mut authorized = false;
    let mut from_browser = false;
    let mut other_host = false;
    let mut headers = 0;
    loop {
        headers += 1;
        if headers > MAX_HEADERS {
            return;
        }
        let Some(h) = read_line(&mut reader) else {
            return;
        };
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let Some((name, value)) = h.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        match name.as_str() {
            "content-length" => length = value.parse().unwrap_or(usize::MAX),
            "authorization" => {
                authorized = same_secret(value, &format!("Bearer {token}"));
            }
            "origin" => from_browser = true,
            "host" => {
                other_host =
                    value != format!("127.0.0.1:{port}") && value != format!("localhost:{port}");
            }
            _ => {}
        }
    }
    if length > 1 << 20 {
        respond(
            &mut conn,
            413,
            &serde_json::json!({"error": "the body is over 1 MiB"}),
        );
        return;
    }
    let mut body = vec![0u8; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let (status, answer) = if from_browser || other_host {
        (
            403,
            serde_json::json!({"error": "requests from web pages are refused"}),
        )
    } else if !authorized {
        (
            401,
            serde_json::json!({"error": "send `Authorization: Bearer <token>`, with the token from .rain/dev-api.json"}),
        )
    } else {
        let body = if body.is_empty() {
            serde_json::Value::Null
        } else {
            match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    respond(
                        &mut conn,
                        400,
                        &serde_json::json!({"error": format!("the body isn't JSON: {e}")}),
                    );
                    return;
                }
            }
        };
        let (reply, answer) = mpsc::channel();
        let req = Request {
            method,
            path,
            body,
            reply,
        };
        if tx.send(crate::dev::Event::Api(req)).is_err() {
            return;
        }
        match answer.recv_timeout(Duration::from_secs(60)) {
            Ok(a) => a,
            Err(_) => (
                504,
                serde_json::json!({"error": "the program didn't answer"}),
            ),
        }
    };
    respond(&mut conn, status, &answer);
}

fn respond(conn: &mut TcpStream, status: u16, body: &serde_json::Value) {
    let text = body.to_string();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        _ => "Error",
    };
    let _ = write!(
        conn,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret("Bearer abc", "Bearer abc"));
        assert!(!same_secret("Bearer abd", "Bearer abc"));
        assert!(!same_secret("Bearer ab", "Bearer abc"));
    }

    /// `.rain` as a symlink (a cloned repository may ship one) or a
    /// folder anyone can write to isn't used for the token.
    #[test]
    fn token_folder_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("rain_dev_api_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        let link = base.join("linked");
        std::os::unix::fs::symlink(base.join("elsewhere"), &link).unwrap();
        assert!(private_folder(&link).is_err());
        let open = base.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_folder(&open).is_err());
        let fresh = base.join("fresh");
        assert!(private_folder(&fresh).is_ok());
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        let _ = std::fs::remove_dir_all(&base);
    }
}
