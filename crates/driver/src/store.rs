//! The content store (phase 2 of the plan for Rain and agents;
//! docs/check-cache.md, "The store"): the work `rain check` and `rain test`
//! did, filed by what it covers rather than by the folder it was done in,
//! so every folder on the machine (each copy of a repository) finds what
//! any other already did.
//!
//! One SQLite database per compiler build, `$RAIN_CACHE_DIR/store/ID/
//! store.db`, in WAL mode: many readers and one writer at a time, like the
//! definition index. On a local disk only (WAL's shared memory doesn't work
//! over network drives). Rows are added or replaced, never edited in
//! place, and hold no paths or positions: a record is keyed by its drop's
//! declarations' fingerprint ([`crate::iface::fingerprint`]), the
//! function's key and its text hash, so one only matches code that is the
//! same; a saved body likewise (its names are resolved again when it's
//! loaded, so any program with that fingerprint can use it). `rain test
//! --cached`'s results are keyed by the test, its flags and the hash of
//! everything it reaches ([`crate::test_cache`]).
//!
//! The store is a cache: a missing or unreadable one is an empty one, and
//! a database of another schema is emptied.

use rusqlite::{Connection, OptionalExtension, params};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The schema's version (the `meta` table's `schema`).
const SCHEMA: &str = "3";

/// How long a writer waits for another to finish.
const WRITE_WAIT: Duration = Duration::from_secs(20);

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS records (
  fingerprint TEXT NOT NULL,
  key TEXT NOT NULL,
  text_hash TEXT NOT NULL,
  drop_name TEXT NOT NULL,
  -- The text hashes of what the function inlines (its generic and
  -- yielding dependencies, and the generic code compiled for it) when it
  -- was saved: the record holds only while those are the same.
  context TEXT NOT NULL,
  -- Every drop's declared names, and the declarations the record used
  -- (check_cache.rs, `names_print` and `Uses::of`): it also holds under
  -- another fingerprint with the same names when those are the same.
  names TEXT NOT NULL,
  uses TEXT NOT NULL,
  record BLOB NOT NULL,
  -- Whether the clone lint (L0010) looked at the function: a record saved
  -- without it doesn't count where the lint is on.
  linted INTEGER NOT NULL,
  used INTEGER NOT NULL,
  PRIMARY KEY (fingerprint, key, text_hash, context)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS records_by_drop ON records (drop_name, fingerprint);
CREATE INDEX IF NOT EXISTS records_by_names ON records (drop_name, names);
CREATE TABLE IF NOT EXISTS bodies (
  fingerprint TEXT NOT NULL,
  key TEXT NOT NULL,
  text_hash TEXT NOT NULL,
  body BLOB NOT NULL,
  used INTEGER NOT NULL,
  PRIMARY KEY (fingerprint, key, text_hash)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS refs_only (
  fingerprint TEXT NOT NULL,
  key TEXT NOT NULL,
  text_hash TEXT NOT NULL,
  drop_name TEXT NOT NULL,
  refs BLOB NOT NULL,
  used INTEGER NOT NULL,
  PRIMARY KEY (fingerprint, key, text_hash)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS refs_only_by_drop ON refs_only (drop_name, fingerprint);
CREATE TABLE IF NOT EXISTS test_results (
  test TEXT NOT NULL,
  flags TEXT NOT NULL,
  inputs_hash TEXT NOT NULL,
  passed INTEGER NOT NULL,
  output TEXT NOT NULL,
  used INTEGER NOT NULL,
  files TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (test, flags, inputs_hash)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS inferred (
  drop_name TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  names TEXT NOT NULL,
  inferred TEXT NOT NULL,
  used INTEGER NOT NULL,
  PRIMARY KEY (drop_name, fingerprint)
) WITHOUT ROWID;
";

/// Rows not used (saved again) for this long are dropped now and then.
const KEEP_UNUSED: Duration = Duration::from_secs(30 * 24 * 3600);

/// The store's file for this compiler build.
pub fn file() -> PathBuf {
    crate::native::cache_dir()
        .join("store")
        .join(crate::cache::identity())
        .join("store.db")
}

/// Seconds since the epoch.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Opens the store to read: `None` if there's none yet, it can't be read,
/// or it has another schema.
pub fn open_read() -> Option<Connection> {
    let f = file();
    if !f.exists() {
        return None;
    }
    let db = Connection::open(&f).ok()?;
    let _ = db.busy_timeout(WRITE_WAIT);
    let schema: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    crate::cache::used(&f);
    (schema.as_deref() == Some(SCHEMA)).then_some(db)
}

/// Opens the store to write, making it (or emptying one of another
/// schema) first.
pub fn open_write() -> rusqlite::Result<Connection> {
    let f = file();
    if let Some(dir) = f.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let db = Connection::open(&f)?;
    db.busy_timeout(WRITE_WAIT)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    let schema: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
            r.get(0)
        })
        .optional()
        .unwrap_or(None);
    if schema.as_deref() != Some(SCHEMA) {
        let tx = db.unchecked_transaction()?;
        for t in [
            "records",
            "bodies",
            "refs_only",
            "inferred",
            "test_results",
            "meta",
        ] {
            tx.execute(&format!("DROP TABLE IF EXISTS {t}"), [])?;
        }
        tx.execute_batch(TABLES)?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
            params![SCHEMA],
        )?;
        tx.commit()?;
    }
    Ok(db)
}

/// Drops rows no save has used for [`KEEP_UNUSED`], at most once a day
/// (the `meta` table's `pruned`). Errors are ignored: it's housekeeping.
pub fn prune(db: &Connection) {
    let t = now();
    let last: i64 = db
        .query_row("SELECT value FROM meta WHERE key = 'pruned'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .ok()
        .flatten()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if t - last < 24 * 3600 {
        return;
    }
    let before = t - KEEP_UNUSED.as_secs() as i64;
    for table in ["records", "bodies", "refs_only", "inferred", "test_results"] {
        let _ = db.execute(
            &format!("DELETE FROM {table} WHERE used < ?1"),
            params![before],
        );
    }
    let _ = db.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('pruned', ?1)",
        params![t.to_string()],
    );
}
