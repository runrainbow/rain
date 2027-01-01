//! `rain cache` (docs/cache.md): what's in the cache, and trimming it.
//!
//! `rain cache` and `rain cache trim --dry-run` only read: no entry is
//! marked used, no compiler build recorded and no trim started.

use crate::cache::{self, KINDS, Rule, Rules, Tally};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::time::SystemTime;

/// Bytes as people read them: `512 B`, `3.4 KiB`, `5.1 GiB`.
pub fn size_text(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// A size as `--max-size` takes it: a number of bytes, or one with `K`,
/// `M`, `G` or `T` (powers of 1024; `KB`, `KiB` and the like mean the same).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let n: f64 = num
        .parse()
        .map_err(|_| format!("`{s}` isn't a size (try 10G or 500M)"))?;
    let unit = unit.trim().to_ascii_lowercase();
    let unit = unit.trim_end_matches("ib").trim_end_matches('b');
    let mult: u64 = match unit {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return Err(format!("`{s}` isn't a size (try 10G or 500M)")),
    };
    Ok((n * mult as f64) as u64)
}

fn ago(now: SystemTime, t: SystemTime) -> String {
    let s = now.duration_since(t).map_or(0, |d| d.as_secs());
    match s {
        0..60 => "just now".to_string(),
        60..3600 => format!("{} minutes ago", s / 60),
        3600..86400 => format!("{:.1} hours ago", s as f64 / 3600.0),
        _ => format!("{:.1} days ago", s as f64 / 86400.0),
    }
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn rule_text(r: Rule, rules: &Rules) -> String {
    match r {
        Rule::Leftover => "leftovers (partial writes, ended processes, trash)".into(),
        Rule::Compiler => format!(
            "from compiler builds that haven't run for {} day",
            cache::GONE_AFTER.as_secs() / 86400
        ),
        Rule::Age => format!(
            "unused for {} days",
            trim_float(rules.max_age.as_secs_f64() / 86400.0)
        ),
        Rule::Size => "least recently used, over --max-size".into(),
    }
}

fn trim_float(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn tally_json(t: &BTreeMap<Rule, Tally>) -> Value {
    let entries: u64 = t.values().map(|x| x.entries).sum();
    let bytes: u64 = t.values().map(|x| x.bytes).sum();
    let rules: serde_json::Map<String, Value> = t
        .iter()
        .map(|(r, x)| {
            (
                r.name().to_string(),
                json!({"entries": x.entries, "bytes": x.bytes}),
            )
        })
        .collect();
    json!({"entries": entries, "bytes": bytes, "rules": rules})
}

fn print_tally(t: &BTreeMap<Rule, Tally>, rules: &Rules) {
    for (r, x) in t {
        if x.entries > 0 {
            println!(
                "  {:>10}  {:>8} entries  {}",
                size_text(x.bytes),
                x.entries,
                rule_text(*r, rules)
            );
        }
    }
}

/// `rain cache` / `rain cache status`.
pub fn status(json_out: bool) -> ExitCode {
    cache::read_only();
    let dir = crate::native::cache_dir_named();
    let now = SystemTime::now();
    let mut scan = cache::scan(&dir);
    let rules = Rules::default();
    cache::decide(&mut scan, &rules, now);
    let would = cache::tally(&scan);
    // Per kind: size and entries.
    let mut per: Vec<(u64, u64)> = vec![(0, 0); KINDS.len()];
    for e in &scan.entries {
        per[e.kind].0 += e.size;
        per[e.kind].1 += 1;
    }
    let total: u64 = per.iter().map(|p| p.0).sum();
    let count: u64 = per.iter().map(|p| p.1).sum();
    let recent = scan
        .ids
        .values()
        .filter(|&&t| now.duration_since(t).unwrap_or_default() < cache::GONE_AFTER)
        .count();
    let last = cache::last_trim(&dir);
    let auto = cache::auto_enabled();
    if json_out {
        let folders: Vec<Value> = KINDS
            .iter()
            .zip(&per)
            .map(|(k, p)| {
                json!({
                    "folder": if k.folder.is_empty() { "." } else { k.folder },
                    "about": k.about,
                    "bytes": p.0,
                    "entries": p.1,
                    "auto": k.auto,
                })
            })
            .collect();
        let other: Vec<Value> = scan
            .other
            .iter()
            .map(|(n, b)| json!({"path": n, "bytes": b}))
            .collect();
        let last_json = last.as_ref().map(|(t, v)| {
            json!({
                "at": unix(*t),
                "trimmed": v["trimmed"].as_bool().unwrap_or(false),
                "auto": v["auto"].as_bool().unwrap_or(false),
                "entries": v["entries"].as_u64().unwrap_or(0),
                "bytes": v["bytes"].as_u64().unwrap_or(0),
            })
        });
        println!(
            "{}",
            json!({
                "version": 1,
                "dir": dir.display().to_string(),
                "folders": folders,
                "other": other,
                "total": {"bytes": total, "entries": count},
                "compilers": {"known": scan.ids.len(), "ran_in_the_last_day": recent},
                "auto_trim": {"enabled": auto, "last": last_json},
                "auto_trim_would_free": tally_json(&would),
            })
        );
        return ExitCode::SUCCESS;
    }
    println!("cache: {}", dir.display());
    for (k, p) in KINDS.iter().zip(&per) {
        if p.1 == 0 && (k.folder.is_empty() || k.folder == "trash") {
            continue;
        }
        let folder = if k.folder.is_empty() {
            "setup-*"
        } else {
            k.folder
        };
        let note = if k.auto {
            ""
        } else {
            " (trimmed only with --git)"
        };
        println!(
            "  {folder:<14} {:>10} {:>8}  {}{note}",
            size_text(p.0),
            p.1,
            k.about
        );
    }
    println!("  {:<14} {:>10} {count:>8}", "total", size_text(total));
    if !scan.other.is_empty() {
        let bytes: u64 = scan.other.iter().map(|o| o.1).sum();
        let names: Vec<&str> = scan.other.iter().take(5).map(|o| o.0.as_str()).collect();
        let more = if scan.other.len() > 5 { ", ..." } else { "" };
        println!(
            "  not Rain's, left alone: {} ({}{more}), {}",
            scan.other.len(),
            names.join(", "),
            size_text(bytes)
        );
    }
    println!(
        "compiler builds: {} known, {recent} ran in the last day",
        scan.ids.len()
    );
    let when = match &last {
        Some((t, v)) if v["trimmed"].as_bool() == Some(true) => format!(
            "last trim {} ({} entries, {})",
            ago(now, *t),
            v["entries"].as_u64().unwrap_or(0),
            size_text(v["bytes"].as_u64().unwrap_or(0))
        ),
        Some((t, _)) => format!("no trim yet; the clock started {}", ago(now, *t)),
        None => "no trim yet".to_string(),
    };
    println!(
        "automatic trim: {} (at most daily; {}=0 turns it off); {when}",
        if auto { "on" } else { "off" },
        cache::AUTO_VAR
    );
    let entries: u64 = would.values().map(|x| x.entries).sum();
    let bytes: u64 = would.values().map(|x| x.bytes).sum();
    println!(
        "an automatic trim now would free {} ({entries} entries){}",
        size_text(bytes),
        if entries > 0 { ":" } else { "" }
    );
    print_tally(&would, &rules);
    ExitCode::SUCCESS
}

/// `rain cache trim`.
pub fn trim(rules: Rules, dry_run: bool, auto: bool, json_out: bool) -> ExitCode {
    cache::read_only();
    let dir = crate::native::cache_dir_named();
    if !dir.is_dir() {
        return report(&dir, &BTreeMap::new(), &rules, dry_run, json_out);
    }
    if dry_run {
        let mut scan = cache::scan(&dir);
        cache::decide(&mut scan, &rules, SystemTime::now());
        return report(&dir, &cache::tally(&scan), &rules, true, json_out);
    }
    if let Err(why) = crate::native::private_dir(&dir) {
        eprintln!("error: can't use the cache directory: {why}");
        return ExitCode::from(1);
    }
    // An automatic trim gives way to one already running; one asked for
    // waits for it.
    let Some(lock) = cache::TrimLock::take(&dir, !auto) else {
        if auto {
            return ExitCode::SUCCESS;
        }
        eprintln!("error: can't take {}", dir.join("trim.lock").display());
        return ExitCode::from(1);
    };
    let mut scan = cache::scan(&dir);
    cache::decide(&mut scan, &rules, SystemTime::now());
    let removed = cache::remove(&dir, &mut scan, &lock);
    cache::record_trim(&dir, &removed, auto);
    drop(lock);
    if auto {
        return ExitCode::SUCCESS;
    }
    report(&dir, &removed, &rules, false, json_out)
}

fn report(
    dir: &Path,
    t: &BTreeMap<Rule, Tally>,
    rules: &Rules,
    dry_run: bool,
    json_out: bool,
) -> ExitCode {
    if json_out {
        let key = if dry_run { "would_free" } else { "freed" };
        println!(
            "{}",
            json!({
                "version": 1,
                "dir": dir.display().to_string(),
                "dry_run": dry_run,
                key: tally_json(t),
            })
        );
        return ExitCode::SUCCESS;
    }
    let entries: u64 = t.values().map(|x| x.entries).sum();
    let bytes: u64 = t.values().map(|x| x.bytes).sum();
    println!(
        "{} {} ({entries} entries) from {}{}",
        if dry_run { "would free" } else { "freed" },
        size_text(bytes),
        dir.display(),
        if entries > 0 { ":" } else { "" }
    );
    print_tally(t, rules);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_parse_and_print() {
        assert_eq!(parse_size("100").unwrap(), 100);
        assert_eq!(parse_size("2K").unwrap(), 2048);
        assert_eq!(parse_size("1.5G").unwrap(), 3 << 29);
        assert_eq!(parse_size("10GiB").unwrap(), 10 << 30);
        assert_eq!(parse_size("500 MB").unwrap(), 500 << 20);
        assert!(parse_size("ten").is_err());
        assert!(parse_size("5X").is_err());
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(5 << 30), "5.0 GiB");
    }
}
