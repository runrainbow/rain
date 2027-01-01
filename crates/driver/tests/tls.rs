//! Rain's HTTPS server against other TLS clients: `openssl s_client` sees
//! the certificate the server-name proc picks for each name (SNI), and
//! `curl --resolve` gets pages over HTTPS, in dev mode and natively; a
//! session resumed for another name than it was made for is refused, and
//! a client that comes back with its session gets in. Each
//! test skips when its tool isn't installed.

mod tmp;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The test certificates (tests/fixtures/tls).
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/tls")
        .canonicalize()
        .unwrap()
}

/// An HTTPS server with a certificate for localhost (the default), a.test
/// and b.test; it prints its port, then serves until killed.
const SERVER: &str = r#"require "http"
require "tls"

def or_none(s : String?) : String
  if t = s
    t.clone
  else
    "?"
  end
end

def context(dir : String) : Tls::Context | Tls::TlsError | IoError
  main = try Tls::Context.server(dir + "/localhost.pem", dir + "/localhost.key")
  a = try Tls::Context.server(dir + "/a.test.pem", dir + "/a.test.key")
  b = try Tls::Context.server(dir + "/b.test.pem", dir + "/b.test.key")
  main.on_server_name!(->(name : String) : Tls::Context? {
    if name == "a.test"
      a.share
    elsif name == "b.test"
      b.share
    else
      nil
    end
  })
  main
end

handler = ->(req : Http::Request) { Http::Response.text("hello #{or_none(req.header("host"))} #{req.method} #{req.body}") }
ctx = context(ARGV[0])
listener = TcpListener.bind("127.0.0.1", 0)
if ctx.is_a?(Tls::Context) && listener.is_a?(TcpListener)
  puts listener.port
  Http::Server.new(handler).serve(listener, tls: ctx)
else
  puts "failed"
end
"#;

/// A running server, killed when dropped.
struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(name: &str, release: bool) -> Server {
    start_program(name, release, SERVER)
}

/// Runs `source` (given the fixtures folder) until it prints its port.
fn start_program(name: &str, release: bool, source: &str) -> Server {
    let dir = tmp::fresh(format!("tls/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.rn"), source).unwrap();
    // Natively, build first and run the binary itself, so killing the
    // child stops the server.
    let mut cmd = if release {
        let built = Command::new(rain_bin())
            .args(["build", "server.rn", "-o", "server"])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join("cache"))
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        Command::new(dir.join("server"))
    } else {
        let mut c = Command::new(rain_bin());
        c.args(["run", "server.rn", "--"]);
        c
    };
    let mut child = cmd
        .arg(fixtures())
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("the server printed {line:?}"));
    Server { child, port }
}

/// The tool's path, if it's installed: Homebrew's OpenSSL 3 first (macOS
/// has LibreSSL as `openssl`).
fn tool(name: &str) -> Option<String> {
    if name == "openssl" {
        for p in [
            "/opt/homebrew/opt/openssl@3/bin/openssl",
            "/usr/local/opt/openssl@3/bin/openssl",
        ] {
            if Path::new(p).exists() {
                return Some(p.to_string());
            }
        }
    }
    let found = Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    found.then(|| name.to_string())
}

/// `openssl s_client` asking for `name`: the certificate's subject and
/// whether it verified against the test CA.
fn s_client(openssl: &str, port: u16, name: &str) -> String {
    let out = Command::new(openssl)
        .args(["s_client", "-connect", &format!("127.0.0.1:{port}")])
        .args(["-servername", name, "-verify_hostname", name])
        .arg("-CAfile")
        .arg(fixtures().join("ca.pem"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let subject = text
        .lines()
        .find_map(|l| l.strip_prefix("subject="))
        .unwrap_or("?")
        .replace(' ', "");
    let verified = text.contains("Verify return code: 0 (ok)");
    format!("{subject} {verified}")
}

fn check_s_client(release: bool) {
    let Some(openssl) = tool("openssl") else {
        eprintln!("skipped: no openssl");
        return;
    };
    let server = start(
        if release {
            "s_client_release"
        } else {
            "s_client"
        },
        release,
    );
    assert_eq!(s_client(&openssl, server.port, "a.test"), "CN=a.test true");
    assert_eq!(s_client(&openssl, server.port, "b.test"), "CN=b.test true");
    assert_eq!(
        s_client(&openssl, server.port, "localhost"),
        "CN=localhost true"
    );
    // No certificate for that name: the default, which doesn't match it.
    assert_eq!(
        s_client(&openssl, server.port, "c.test"),
        "CN=localhost false"
    );
}

#[test]
fn s_client_sees_the_certificate_for_each_name() {
    check_s_client(false);
}

#[test]
fn s_client_sees_the_certificate_for_each_name_natively() {
    check_s_client(true);
}

/// `curl --resolve NAME:PORT:127.0.0.1 https://NAME:PORT/`, trusting the
/// test CA: the body, or curl's error.
fn curl(curl: &str, port: u16, name: &str, data: Option<&str>) -> String {
    let mut cmd = Command::new(curl);
    cmd.args(["-sS", "--max-time", "10", "--resolve"])
        .arg(format!("{name}:{port}:127.0.0.1"))
        .arg("--cacert")
        .arg(fixtures().join("ca.pem"));
    if let Some(d) = data {
        cmd.args(["--data", d]);
    }
    let out = cmd.arg(format!("https://{name}:{port}/")).output().unwrap();
    if out.status.success() {
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        format!("curl failed ({})", out.status.code().unwrap_or(-1))
    }
}

fn check_curl(release: bool) {
    let Some(curl_path) = tool("curl") else {
        eprintln!("skipped: no curl");
        return;
    };
    let server = start(if release { "curl_release" } else { "curl" }, release);
    let p = server.port;
    assert_eq!(
        curl(&curl_path, p, "a.test", None),
        format!("hello a.test:{p} GET ")
    );
    assert_eq!(
        curl(&curl_path, p, "b.test", Some("x=1")),
        format!("hello b.test:{p} POST x=1")
    );
    assert_eq!(
        curl(&curl_path, p, "localhost", None),
        format!("hello localhost:{p} GET ")
    );
    // The default certificate isn't for c.test.
    assert!(curl(&curl_path, p, "c.test", None).starts_with("curl failed"));
}

#[test]
fn curl_gets_pages_over_https() {
    check_curl(false);
}

#[test]
fn curl_gets_pages_over_https_natively() {
    check_curl(true);
}

/// A TLS server whose default context asks for no client certificate and
/// whose context for b.test requires one (`ForcePeer`). Each connection
/// that gets through the handshake is answered "served NAME".
const RESUME_SERVER: &str = r#"require "tls"

def context(dir : String) : Tls::Context | Tls::TlsError | IoError
  main = try Tls::Context.server(dir + "/localhost.pem", dir + "/localhost.key")
  b = try Tls::Context.server(dir + "/b.test.pem", dir + "/b.test.key")
  try b.ca_certificates!(dir + "/ca.pem")
  b.verify_mode = Tls::VerifyMode::ForcePeer
  main.on_server_name!(->(name : String) : Tls::Context? { name == "b.test" ? b.share : nil })
  main
end

def serve_one(listener : TcpListener, ctx : Tls::Context) : Nil | IoError | Cancelled
  tcp = try listener.accept
  tls = Tls::Socket.server(tcp, ctx)
  if tls.is_a?(Tls::Socket)
    name = if h = tls.hostname
             h.clone
           else
             "none"
           end
    _ = tls.write!("served #{name}\n")
  end
  nil
end

ctx = context(ARGV[0])
listener = TcpListener.bind("127.0.0.1", 0)
if ctx.is_a?(Tls::Context) && listener.is_a?(TcpListener)
  puts listener.port
  while true
    _ = serve_one(listener, ctx)
  end
else
  puts "failed"
end
"#;

/// `openssl s_client` at `version` asking for `name` (None: no name),
/// saving its session to `out` or resuming the one in `resume`, with the
/// client certificate when `cert`: "Reused" or "New", then the server's
/// answer ("served NAME", or "-" when the handshake was refused).
fn s_client_session(
    openssl: &str,
    port: u16,
    version: &str,
    name: Option<&str>,
    session: (&str, &Path),
    cert: bool,
) -> String {
    let mut cmd = Command::new(openssl);
    cmd.args(["s_client", version, "-ign_eof", "-connect"])
        .arg(format!("127.0.0.1:{port}"))
        .arg("-CAfile")
        .arg(fixtures().join("ca.pem"))
        .arg(session.0)
        .arg(session.1);
    match name {
        Some(n) => cmd.args(["-servername", n]),
        None => cmd.arg("-noservername"),
    };
    if cert {
        cmd.arg("-cert")
            .arg(fixtures().join("client.pem"))
            .arg("-key")
            .arg(fixtures().join("client.key"));
    }
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let how = if text.contains("Reused,") {
        "Reused"
    } else {
        "New"
    };
    // OpenSSL 3.5's s_client ends a session ticket's dump without a line
    // break, so the answer can follow it on the same line.
    let served = text
        .lines()
        .find_map(|l| l.find("served ").map(|i| &l[i..]))
        .unwrap_or("-");
    format!("{how} {served}")
}

/// CVE-CHECKLIST H-59 (Go's CVE-2025-68121): a resumed session skips the
/// server-name proc, so one made for a.test (no client certificate) and
/// resumed with SNI b.test would be served as b.test without b.test's
/// required certificate. A session is good only for the name it was made
/// for, and b.test gives none, since it checks its clients: under any other
/// name the handshake is a full one, TLS 1.3 and 1.2.
#[test]
fn a_session_resumes_only_for_its_own_name() {
    let Some(openssl) = tool("openssl") else {
        eprintln!("skipped: no openssl");
        return;
    };
    let server = start_program("resume", false, RESUME_SERVER);
    let p = server.port;
    let dir = tmp::root().join("tls/resume");
    for version in ["-tls1_3", "-tls1_2"] {
        let a = dir.join(format!("a{version}.pem"));
        let none = dir.join(format!("none{version}.pem"));
        let b = dir.join(format!("b{version}.pem"));
        let full = |name, file: &Path, cert| {
            s_client_session(&openssl, p, version, name, ("-sess_out", file), cert)
        };
        let resume = |name, file: &Path| {
            s_client_session(&openssl, p, version, name, ("-sess_in", file), false)
        };
        assert_eq!(full(Some("a.test"), &a, false), "New served a.test");
        assert_eq!(full(None, &none, false), "New served none");
        assert_eq!(full(Some("b.test"), &b, true), "New served b.test");
        // Without a session, b.test needs the certificate.
        assert_eq!(full(Some("b.test"), &dir.join("x.pem"), false), "New -");
        assert_eq!(resume(Some("a.test"), &a), "Reused served a.test");
        assert_eq!(resume(None, &none), "Reused served none");
        assert!(!b.exists(), "a server that checks clients gave a session");
        // Another name's session doesn't stand in for the certificate, and
        // isn't taken for a name that needs none either.
        assert_eq!(resume(Some("b.test"), &a), "New -");
        assert_eq!(resume(Some("b.test"), &none), "New -");
        assert_eq!(resume(None, &a), "New served none");
    }
}

/// An HTTPS server with a certificate of its own for a.test, or, when
/// `MEMBERS` is true, one that requires client certificates.
const RETURNING_SERVER: &str = r#"require "http"
require "tls"

def serve(dir : String) : Nil | Tls::TlsError | IoError
  context = try Tls::Context.server(dir + "/localhost.pem", dir + "/localhost.key")
  if MEMBERS
    try context.ca_certificates!(dir + "/ca.pem")
    context.verify_mode = Tls::VerifyMode::ForcePeer
  else
    a = try Tls::Context.server(dir + "/a.test.pem", dir + "/a.test.key")
    context.on_server_name!(->(name : String) : Tls::Context? { name == "a.test" ? a.share : nil })
  end
  listener = try TcpListener.bind("127.0.0.1", 0)
  puts listener.port
  STDOUT.flush
  _ = Http::Server.new { |request| Http::Response.text("a page") }.serve(listener, tls: context)
  nil
end

_ = serve(ARGV[0])
"#;

/// A client that comes back with its session gets in as a new one does,
/// whether the server resumes it or not (2026-12-27): OpenSSL doesn't ask
/// for the certificate on a resumed handshake, so a name with a context of
/// its own stayed on the default one and the HTTP server answered 421; and
/// a server that checks client certificates failed every resumed handshake.
#[test]
fn a_returning_client_gets_in_again() {
    let Some(openssl) = tool("openssl") else {
        eprintln!("skipped: no openssl");
        return;
    };
    let members_only = RETURNING_SERVER.replace("MEMBERS", "true");
    let server = start_program(
        "returning",
        false,
        &RETURNING_SERVER.replace("MEMBERS", "false"),
    );
    let members_server = start_program("returning_members", false, &members_only);
    let (named, members) = (server.port, members_server.port);
    let dir = tmp::root().join("tls/returning");
    let get = |port: u16, name: &str, version: &str, session: (&str, &Path), cert: bool| {
        let mut cmd = Command::new(&openssl);
        cmd.args(["s_client", version, "-ign_eof", "-servername", name])
            .args(["-connect", &format!("127.0.0.1:{port}")])
            .arg("-CAfile")
            .arg(fixtures().join("ca.pem"))
            .arg(session.0)
            .arg(session.1);
        if cert {
            cmd.arg("-cert").arg(fixtures().join("client.pem"));
            cmd.arg("-key").arg(fixtures().join("client.key"));
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // A refused handshake may close the pipe first.
        let _ = write!(
            child.stdin.take().unwrap(),
            "GET / HTTP/1.1\r\nHost: {name}:{port}\r\nConnection: close\r\n\r\n"
        );
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines()
            .find_map(|l| l.find("HTTP/1.1 ").map(|i| l[i + 9..i + 12].to_string()))
            .unwrap_or("refused".to_string())
    };
    for version in ["-tls1_3", "-tls1_2"] {
        let a = dir.join(format!("a{version}.pem"));
        let m = dir.join(format!("m{version}.pem"));
        assert_eq!(
            get(named, "a.test", version, ("-sess_out", &a), false),
            "200"
        );
        assert_eq!(
            get(named, "a.test", version, ("-sess_in", &a), false),
            "200"
        );
        assert_eq!(
            get(members, "localhost", version, ("-sess_out", &m), true),
            "200"
        );
        // It gives no session to come back with. A client that brings one
        // all the same, made elsewhere, has its certificate checked anew.
        assert!(!m.exists(), "a server that checks clients gave a session");
        assert_eq!(
            get(members, "localhost", version, ("-sess_in", &a), true),
            "200"
        );
        // Neither no certificate nor a session made elsewhere gets past
        // the check.
        let x = dir.join("x.pem");
        assert_eq!(
            get(members, "localhost", version, ("-sess_out", &x), false),
            "refused"
        );
        assert_eq!(
            get(members, "localhost", version, ("-sess_in", &a), false),
            "refused"
        );
    }
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}

/// A client picks the name it asks for, so a panic over one in the
/// program's proc ends that client's connection and nothing else
/// (2026-12-27): it ended the whole server, in the handshake and again
/// when a request's `host` was looked up.
#[test]
fn a_panic_over_a_name_ends_one_connection() {
    let Some(openssl) = tool("openssl") else {
        eprintln!("skipped: no openssl");
        return;
    };
    let source = RETURNING_SERVER.replace("MEMBERS", "false").replace(
        "{ name == \"a.test\" ? a.share : nil }",
        "{ name == \"bad.test\" ? panic(\"no such name\") : name == \"a.test\" ? a.share : nil }",
    );
    assert!(source.contains("no such name"));
    let server = start_program("panicking_name", false, &source);
    let port = server.port;
    let get = |name: &str, host: &str| {
        let mut child = Command::new(&openssl)
            .args(["s_client", "-ign_eof", "-servername", name])
            .args(["-connect", &format!("127.0.0.1:{port}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = write!(
            child.stdin.take().unwrap(),
            "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
        );
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines()
            .find_map(|l| l.find("HTTP/1.1 ").map(|i| l[i + 9..i + 12].to_string()))
            .unwrap_or("refused".to_string())
    };
    assert_eq!(get("a.test", "a.test"), "200");
    assert_eq!(get("bad.test", "bad.test"), "refused");
    assert_eq!(get("a.test", "bad.test"), "421");
    assert_eq!(get("a.test", "other.test"), "421");
    assert_eq!(get("a.test", "A.test."), "200");
}
