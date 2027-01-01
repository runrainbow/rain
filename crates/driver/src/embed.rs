//! `embed("pattern")` and `embed_text("file")` (SPEC §11): finding the
//! files a call names when its drop is loaded. Patterns use `Dir.glob`'s
//! syntax and are relative to the calling file; keys are relative to the
//! pattern's base (its folders before the first glob character). Hidden
//! names, symlinks and anything but regular files are left out, and every
//! file must be inside the drop's folder.

use std::path::{Path, PathBuf};

/// One embedded file.
#[derive(Clone, Debug)]
pub struct EmbeddedFile {
    /// Its path under the pattern's base, with `/` (`css/site.css`).
    pub key: String,
    /// Its name in the program: the drop's name, then its path in the drop
    /// (`app/public/css/site.css`). The same on every machine.
    pub id: String,
    /// Where it is, absolute (dev mode reads it again from here).
    pub path: PathBuf,
    /// Its contents when the drop was loaded.
    pub bytes: std::sync::Arc<[u8]>,
}

/// An `embed` or `embed_text` call of a file.
#[derive(Clone, Debug)]
pub struct EmbedCall {
    /// The pattern as written.
    pub pattern: String,
    /// `embed_text`.
    pub text: bool,
    /// What it matched, sorted by key.
    pub files: Vec<EmbeddedFile>,
}

/// Why a call can't embed: E0219 (`missing`) or E0220.
pub struct EmbedError {
    pub missing: bool,
    pub message: String,
}

fn fail(message: String) -> EmbedError {
    EmbedError {
        missing: false,
        message,
    }
}

/// Whether a pattern segment has glob characters.
fn is_glob(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// The files `pattern` (relative to `dir`) names, for drop `drop` whose
/// folder is `root`.
pub fn resolve(
    dir: &Path,
    pattern: &str,
    text: bool,
    drop: &str,
    root: &Path,
) -> Result<EmbedCall, EmbedError> {
    if pattern.is_empty() || pattern.starts_with('/') {
        return Err(fail(format!(
            "`{pattern}` isn't a relative path: patterns are relative to this file"
        )));
    }
    if text && is_glob(pattern) {
        return Err(fail(format!(
            "`embed_text` takes one file, and `{pattern}` is a pattern; use `embed` for several"
        )));
    }
    // Compared as absolute paths: the drop's folder may be `.`.
    let abs = |p: &Path| {
        crate::drop::normalize(&std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
    };
    let shown = crate::display(root);
    let root = abs(root);
    let mut found: std::collections::BTreeMap<String, PathBuf> = Default::default();
    let Some(alternatives) = expand_braces(pattern) else {
        return Err(fail(format!(
            "`{pattern}` spells out to more than {MAX_ALTERNATIVES} patterns"
        )));
    };
    for p in alternatives {
        let segs: Vec<&str> = p
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        let first_glob = segs.iter().position(|s| is_glob(s)).unwrap_or(segs.len());
        // A pattern without globs names one file, keyed by its name.
        let base_len = if first_glob == segs.len() {
            segs.len().saturating_sub(1)
        } else {
            first_glob
        };
        let mut base = dir.to_path_buf();
        for s in &segs[..base_len] {
            base.push(s);
        }
        let base = crate::drop::normalize(&base);
        if !abs(&base).starts_with(&root) {
            return Err(fail(format!(
                "`{pattern}` reaches outside the drop's folder (`{shown}`)"
            )));
        }
        walk(&base, &segs[base_len..], String::new(), &mut found);
    }
    if found.is_empty() {
        return Err(EmbedError {
            missing: true,
            message: format!("`{pattern}` matches no file"),
        });
    }
    // Through the file system as it is: a folder on the way may be a
    // symlink to somewhere else (`src/link -> ../../outside`), which the
    // check on the pattern's text can't see (security review 2026-10-30).
    let real_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut files = Vec::new();
    for (key, path) in found {
        let inside = std::fs::canonicalize(&path).is_ok_and(|real| real.starts_with(&real_root));
        if !inside {
            return Err(fail(format!(
                "`{}` is outside the drop's folder (`{shown}`) once symlinks are followed",
                crate::display(&path)
            )));
        }
        let bytes = std::fs::read(&path).map_err(|e| {
            fail(format!(
                "can't read `{}`: {}",
                crate::display(&path),
                crate::drop::io_reason(&e)
            ))
        })?;
        if text && std::str::from_utf8(&bytes).is_err() {
            return Err(fail(format!(
                "`{}` isn't UTF-8 text; use `embed` for bytes",
                crate::display(&path)
            )));
        }
        // Dev builds read it from its absolute path, wherever they run.
        let path = abs(&path);
        let rel = path
            .strip_prefix(&root)
            .map(|r| {
                r.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_else(|_| key.clone());
        files.push(EmbeddedFile {
            id: format!("{drop}/{rel}"),
            key,
            path,
            bytes: bytes.into(),
        });
    }
    Ok(EmbedCall {
        pattern: pattern.to_string(),
        text,
        files,
    })
}

/// Adds the regular files under `at` that match `rest`, keyed by `prefix`
/// and their path below `at`.
fn walk(
    at: &Path,
    rest: &[&str],
    prefix: String,
    out: &mut std::collections::BTreeMap<String, PathBuf>,
) {
    let Some((seg, more)) = rest.split_first() else {
        // A pattern without globs: `at` is the file itself.
        if let Ok(m) = std::fs::symlink_metadata(at)
            && m.file_type().is_file()
            && let Some(name) = at.file_name()
        {
            let key = if prefix.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                prefix
            };
            out.insert(key, at.to_path_buf());
        }
        return;
    };
    let join = |p: &str, n: &str| {
        if p.is_empty() {
            n.to_string()
        } else {
            format!("{p}/{n}")
        }
    };
    if *seg == "**" {
        // Zero folders, then each folder below.
        walk(at, more, prefix.clone(), out);
        for (name, path, m) in children(at) {
            if m.is_dir() {
                walk(&path, rest, join(&prefix, &name), out);
            } else if more.is_empty() && m.is_file() {
                out.insert(join(&prefix, &name), path);
            }
        }
        return;
    }
    if !is_glob(seg) {
        let path = at.join(seg);
        let key = join(&prefix, seg);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if more.is_empty() && m.is_file() => {
                out.insert(key, path);
            }
            Ok(m) if !more.is_empty() && m.is_dir() => walk(&path, more, key, out),
            _ => {}
        }
        return;
    }
    for (name, path, m) in children(at) {
        if !matches(seg, &name) {
            continue;
        }
        if more.is_empty() {
            if m.is_file() {
                out.insert(join(&prefix, &name), path);
            }
        } else if m.is_dir() {
            walk(&path, more, join(&prefix, &name), out);
        }
    }
}

/// The entries of a folder that aren't hidden or symlinks, sorted.
fn children(at: &Path) -> Vec<(String, PathBuf, std::fs::FileType)> {
    let Ok(rd) = std::fs::read_dir(at) else {
        return Vec::new();
    };
    let mut out: Vec<_> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let t = e.file_type().ok()?;
            (!name.starts_with('.') && !t.is_symlink()).then(|| (name, e.path(), t))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The most patterns `{...}` groups may spell out to (`File::MAX_ALTERNATIVES`
/// in std/os/file.rn): `{a,b}` twenty times was a million (security review
/// finding 28, 2026-11-02).
const MAX_ALTERNATIVES: usize = 4096;

/// `{a,b}` alternatives, expanded (nested ones too), as `Dir.glob` does;
/// `None` past [`MAX_ALTERNATIVES`].
fn expand_braces(p: &str) -> Option<Vec<String>> {
    let bytes: Vec<char> = p.chars().collect();
    let Some(open) = bytes.iter().position(|&c| c == '{') else {
        return Some(vec![p.to_string()]);
    };
    let mut depth = 0;
    let mut close = None;
    let mut commas = Vec::new();
    for (i, &c) in bytes.iter().enumerate().skip(open) {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            ',' if depth == 1 => commas.push(i),
            _ => {}
        }
    }
    let Some(close) = close else {
        return Some(vec![p.to_string()]);
    };
    let head: String = bytes[..open].iter().collect();
    let tail: String = bytes[close + 1..].iter().collect();
    let mut cuts = vec![open];
    cuts.extend(&commas);
    cuts.push(close);
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let alt: String = bytes[w[0] + 1..w[1]].iter().collect();
        let more = expand_braces(&format!("{head}{alt}{tail}"))?;
        if out.len() + more.len() > MAX_ALTERNATIVES {
            return None;
        }
        out.extend(more);
    }
    Some(out)
}

/// Whether `name` matches one segment: `*`, `?`, `[a-z]` and `[!a]`/`[^a]`.
/// Every element but `*` takes one character, so only the last `*` and
/// where its text started are kept: a mismatch gives that `*` one more
/// character (linear steps per character; it was exponential, security
/// review finding 28).
fn matches(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // How many pattern characters the element at `i` spans when it takes
    // `c`, or 0.
    fn element(p: &[char], i: usize, c: char) -> usize {
        match p[i] {
            '?' => 1,
            '[' => {
                let Some(end) = p[i + 1..].iter().position(|&x| x == ']').map(|e| i + 1 + e) else {
                    return usize::from(c == '[');
                };
                let mut set = &p[i + 1..end];
                let negate = matches!(set.first(), Some('!' | '^'));
                if negate {
                    set = &set[1..];
                }
                let mut hit = false;
                let mut k = 0;
                while k < set.len() {
                    if k + 2 < set.len() && set[k + 1] == '-' {
                        hit |= set[k] <= c && c <= set[k + 2];
                        k += 3;
                    } else {
                        hit |= set[k] == c;
                        k += 1;
                    }
                }
                if hit != negate { end + 1 - i } else { 0 }
            }
            '\\' if i + 1 < p.len() => {
                if p[i + 1] == c {
                    2
                } else {
                    0
                }
            }
            x => usize::from(x == c),
        }
    }
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            while pi < p.len() && p[pi] == '*' {
                pi += 1;
            }
            star = Some((pi, ni));
            continue;
        }
        let w = if pi < p.len() {
            element(&p, pi, n[ni])
        } else {
            0
        };
        if w > 0 {
            pi += w;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            star = Some((sp, sn + 1));
            pi = sp;
            ni = sn + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_match_like_dir_glob() {
        assert!(matches("*.css", "site.css"));
        assert!(!matches("*.css", "site.cs"));
        assert!(matches("a?c", "abc"));
        assert!(matches("[a-c]x", "bx"));
        assert!(!matches("[!a-c]x", "bx"));
        assert!(matches("\\*", "*"));
        assert!(matches("*", ""));
        assert!(matches("[", "["));
        // Linear, not exponential (security review finding 28).
        assert!(!matches(&format!("{}b", "*a".repeat(30)), &"a".repeat(60)));
        assert!(matches(&"*a".repeat(30), &"a".repeat(60)));
        assert!(matches("*a*?*[a]*", "aaaa"));
    }

    #[test]
    fn braces_expand() {
        assert_eq!(expand_braces("a.{js,css}").unwrap(), ["a.js", "a.css"]);
        assert_eq!(
            expand_braces("{x,y{1,2}}/z").unwrap(),
            ["x/z", "y1/z", "y2/z"]
        );
        assert_eq!(expand_braces("plain").unwrap(), ["plain"]);
        assert_eq!(expand_braces(&"{a,b}".repeat(12)).unwrap().len(), 4096);
        assert!(expand_braces(&"{a,b}".repeat(40)).is_none());
    }
}
