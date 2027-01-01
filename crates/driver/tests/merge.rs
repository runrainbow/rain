//! `rain merge`, on its own and as a Git merge driver (docs/merge.md).

mod tmp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn rain(args: &[&str], dir: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env_remove("RAIN_MERGE_LOG")
        .output()
        .unwrap()
}

fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(name);
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

fn read(p: PathBuf) -> String {
    std::fs::read_to_string(p).unwrap()
}

const BASE: &str = "\
struct Cart
  getter items : Int64

  def total : Int64
    items * 2
  end
end

def tax_for(amount : Int64) : Int64
  amount // 10
end
";

fn ours() -> String {
    BASE.replace(
        "    items * 2\n  end\nend",
        "    items * 2\n  end\n\n  def a : Int64\n    1\n  end\nend",
    )
}

fn theirs() -> String {
    BASE.replace(
        "    items * 2\n  end\nend",
        "    items * 2\n  end\n\n  def b : Int64\n    2\n  end\nend",
    )
}

#[test]
fn a_clean_merge_is_written_into_ours() {
    let dir = scratch(
        "merge-clean",
        &[
            ("base.rn", BASE),
            ("ours.rn", &ours()),
            ("theirs.rn", &theirs()),
        ],
    );
    let out = rain(&["merge", "base.rn", "ours.rn", "theirs.rn"], &dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let m = read(dir.join("ours.rn"));
    assert!(
        m.contains("  def a : Int64\n    1\n  end\n\n  def b : Int64\n    2\n  end\nend"),
        "{m}"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("merged by definition"), "{err}");
}

#[test]
fn one_definition_from_both_sides_is_placed_once() {
    // Ours replaces b with c, theirs
    // adds c after b. It used to place c twice and exit 0.
    let base = "struct App\n  def a : Int64\n    1\n  end\n\n  def b : Int64\n    2\n  end\nend\n";
    let ours = base.replace("def b", "def c");
    let theirs = base.replace(
        "    2\n  end\nend",
        "    2\n  end\n\n  def c : Int64\n    2\n  end\nend",
    );
    let dir = scratch(
        "merge-once",
        &[
            ("base.rn", base),
            ("ours.rn", &ours),
            ("theirs.rn", &theirs),
        ],
    );
    let out = rain(
        &["merge", "base.rn", "ours.rn", "theirs.rn", "-o", "-"],
        &dir,
    );
    assert_eq!(out.status.code(), Some(0));
    let m = String::from_utf8_lossy(&out.stdout);
    assert_eq!(m.matches("def c").count(), 1, "{m}");
    assert!(!m.contains("def b"), "{m}");
}

#[test]
fn drafts_are_named_and_put_back_from_the_reference() {
    let typed =
        BASE.replace("items * 2", "items * 2\n    x = compute(") + "\n## d open\ndef d : Int64\n";
    let dir = scratch("drafts", &[("typed.rn", &typed), ("main.rn", BASE)]);
    let out = rain(
        &["drafts", "typed.rn", "--from", "main.rn", "-o", "-"],
        &dir,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), BASE);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("rain drafts: typed.rn: 2"), "{err}");
    assert!(
        err.contains(
            "  draft: Cart#total/0 (lines 4-7): put back as the reference has Cart#total/0"
        ),
        "{err}"
    );
    assert!(
        err.contains("  draft: d/0 (lines 14-15): left out (not in the reference)"),
        "{err}"
    );
    // Only named: nothing written.
    let named = rain(&["drafts", "typed.rn"], &dir);
    assert_eq!(named.status.code(), Some(0));
    assert!(named.stdout.is_empty());
    assert_eq!(read(dir.join("typed.rn")), typed);
}

#[test]
fn a_conflict_has_markers_around_the_one_definition_and_exits_1() {
    let o = BASE.replace("items * 2", "items * 3");
    let t = BASE
        .replace("items * 2", "items * 4")
        .replace("// 10", "// 5");
    let dir = scratch(
        "merge-conflict",
        &[("base.rn", BASE), ("ours.rn", &o), ("theirs.rn", &t)],
    );
    let out = rain(
        &[
            "merge",
            "base.rn",
            "ours.rn",
            "theirs.rn",
            "-o",
            "-",
            "-L",
            "mine",
            "-L",
            "old",
            "-L",
            "main",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));
    let m = String::from_utf8_lossy(&out.stdout);
    assert!(m.contains("<<<<<<< mine\n  def total : Int64\n    items * 3\n  end\n=======\n  def total : Int64\n    items * 4\n  end\n>>>>>>> main\n"), "{m}");
    assert!(m.contains("amount // 5"), "{m}");
    assert_eq!(m.matches("<<<<<<<").count(), 1);
    // -o -: OURS is left as it was.
    assert_eq!(read(dir.join("ours.rn")), o);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("conflict: Cart#total/0: both changed it"),
        "{err}"
    );
}

#[test]
fn a_half_typed_version_is_merged_line_by_line_or_by_layout() {
    let o = ours().replace("amount // 10", "amount // 10\n  x = compute(");
    let dir = scratch(
        "merge-unparsed",
        &[("base.rn", BASE), ("ours.rn", &o), ("theirs.rn", &theirs())],
    );
    let out = rain(
        &["merge", "base.rn", "ours.rn", "theirs.rn", "-o", "-"],
        &dir,
    );
    // Git's line merge: two methods added at one place conflict.
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("merged line by line") && err.contains("doesn't parse: ours"),
        "{err}"
    );
    let out = rain(
        &[
            "merge",
            "base.rn",
            "ours.rn",
            "theirs.rn",
            "-o",
            "-",
            "--layout",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let m = String::from_utf8_lossy(&out.stdout);
    assert!(
        m.contains("x = compute(") && m.contains("def a") && m.contains("def b"),
        "{m}"
    );
}

#[test]
fn the_log_gets_a_line_per_merge() {
    let dir = scratch(
        "merge-log",
        &[
            ("base.rn", BASE),
            ("ours.rn", &ours()),
            ("theirs.rn", &theirs()),
        ],
    );
    let out = Command::new(rain_bin())
        .args([
            "merge",
            "base.rn",
            "ours.rn",
            "theirs.rn",
            "--path",
            "src/cart.rn",
            "-q",
        ])
        .current_dir(&dir)
        .env("RAIN_MERGE_LOG", dir.join("log.jsonl"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    let log = read(dir.join("log.jsonl"));
    let v: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
    assert_eq!(v["path"], "src/cart.rn");
    assert_eq!(v["split"], "syntax");
    assert_eq!(v["hunks"], 0);
}

fn git(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .output()
        .unwrap();
    assert!(
        out.status.success() || args[0] == "merge",
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// Two branches each add a method at the end of one type: Git's own merge
/// conflicts, `rain merge` as the merge driver doesn't.
#[test]
fn as_a_git_merge_driver() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for driver in [false, true] {
        let dir = scratch(
            if driver {
                "merge-git-driver"
            } else {
                "merge-git-plain"
            },
            &[("src/cart.rn", BASE)],
        );
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.email", "t@example.invalid"]);
        git(&dir, &["config", "user.name", "t"]);
        if driver {
            std::fs::write(dir.join(".gitattributes"), "*.rn merge=rain\n").unwrap();
            let cmd = format!("{} merge %O %A %B --path %P", rain_bin());
            git(&dir, &["config", "merge.rain.driver", &cmd]);
        }
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        git(&dir, &["checkout", "-q", "-b", "other"]);
        std::fs::write(dir.join("src/cart.rn"), theirs()).unwrap();
        git(&dir, &["commit", "-q", "-am", "b"]);
        git(&dir, &["checkout", "-q", "main"]);
        std::fs::write(dir.join("src/cart.rn"), ours()).unwrap();
        git(&dir, &["commit", "-q", "-am", "a"]);
        let out = git(&dir, &["merge", "-q", "--no-edit", "other"]);
        let text = read(dir.join("src/cart.rn"));
        if driver {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(text.contains("def a") && text.contains("def b") && !text.contains("<<<<<<<"));
        } else {
            assert!(!out.status.success());
            assert!(text.contains("<<<<<<<"));
        }
    }
}

/// Audit T-1: a line merge wrote the three
/// versions into `TMPDIR/rain-merge-PID-0`, reusing the folder if it was
/// there and following symlinks in it. In the shared /tmp another user can
/// make that folder first (PIDs are predictable) and plant `base -> any
/// file of the victim's`. Here the shell makes the folder and execs rain
/// merge, which keeps its PID.
#[test]
fn a_line_merge_never_writes_into_a_folder_someone_else_made() {
    let dir = scratch(
        "merge_tmp_symlink",
        &[
            ("base.rn", "not rain {\n"),
            ("ours.rn", "not rain {\nours\n"),
            ("theirs.rn", "not rain {\ntheirs\n"),
            ("victim.txt", "the victim's file\n"),
        ],
    );
    let shared = dir.join("shared-tmp");
    std::fs::create_dir(&shared).unwrap();
    let script = r#"
        d="$TMPDIR/rain-merge-$$-0"
        mkdir "$d" && ln -s "$VICTIM" "$d/base" && ln -s "$VICTIM" "$d/ours" && ln -s "$VICTIM" "$d/theirs"
        exec "$RAIN" merge -q base.rn ours.rn theirs.rn
    "#;
    let out = Command::new("/bin/sh")
        .args(["-c", script])
        .current_dir(&dir)
        .env("TMPDIR", &shared)
        .env("VICTIM", dir.join("victim.txt"))
        .env("RAIN", rain_bin())
        .env_remove("RAIN_MERGE_LOG")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(read(dir.join("victim.txt")), "the victim's file\n");
    assert!(read(dir.join("ours.rn")).contains("<<<<<<<"));
    // Nothing of rain merge's is left in the temporary folder.
    let left: Vec<_> = std::fs::read_dir(&shared)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
