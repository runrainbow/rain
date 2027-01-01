//! Saving and loading spans: inside one definition (a function's checked
//! body, kept by `rain check`'s cache and by interface files so builds can
//! load it), inside one file (a file's declarations, kept by interface
//! files), or not at all (hashing what a tree says, wherever it is).
//!
//! While [`saving`] runs, a [`Span`] serializes as its offsets from the
//! start of the definition it belongs to. A span outside the definition (in
//! another file, or before its start or after its end) can't be moved with
//! it, so it marks the save as failed. While [`loading`] runs, the offsets
//! are placed at the definition's position today, which may differ when
//! code above it changed. [`in_file`] does the same with a whole file's
//! offsets, and [`hashing`] writes every span as nothing in particular.
//!
//! Loading treats its input as untrusted: offsets past the definition or
//! the file, or reversed, fail the load, and [`nest`] bounds how deeply
//! the trees being loaded may nest.

use crate::source::{FileId, Span};
use serde::de::{Deserialize, Deserializer, Error as _};
use serde::ser::{Serialize, Serializer};
use std::cell::{Cell, RefCell};

/// What spans mean while (de)serializing.
#[derive(Clone)]
enum Mode {
    /// Relative to this definition.
    Def(Span),
    /// Offsets in this file; while loading, its text, to check them.
    File(FileId, Option<std::rc::Rc<str>>),
    /// Hashing: every span is written the same.
    Hash,
}

thread_local! {
    /// What spans are relative to, and whether a span fell outside it.
    static MODE: RefCell<Option<Mode>> = const { RefCell::new(None) };
    static OUTSIDE: Cell<bool> = const { Cell::new(false) };
    /// How deeply nested the tree being loaded is ([`nest`]).
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn with_mode<R>(mode: Mode, f: impl FnOnce() -> R) -> (R, bool) {
    let old = MODE.with(|m| m.replace(Some(mode)));
    let old_outside = OUTSIDE.with(|o| o.replace(false));
    let r = f();
    MODE.with(|m| *m.borrow_mut() = old);
    let outside = OUTSIDE.with(|o| o.replace(old_outside));
    (r, outside)
}

/// Runs `f` with spans saved relative to `def`. Returns its result, or
/// `None` if a span was outside `def`.
pub fn saving<R>(def: Span, f: impl FnOnce() -> R) -> Option<R> {
    let (r, outside) = with_mode(Mode::Def(def), f);
    (!outside).then_some(r)
}

/// Runs `f` with saved spans placed relative to `def`, today's position of
/// the definition they were saved with. A saved span that doesn't fit in
/// `def` fails the load.
pub fn loading<R>(def: Span, f: impl FnOnce() -> R) -> R {
    with_mode(Mode::Def(def), f).0
}

/// Runs `f` with spans saved as offsets in `file`: `None` if a span was in
/// another file. Loading (with `text`, the file's text today) places them
/// in `file`, and fails on offsets that aren't inside `text` at character
/// boundaries.
pub fn in_file<R>(file: FileId, text: Option<&str>, f: impl FnOnce() -> R) -> Option<R> {
    let (r, outside) = with_mode(Mode::File(file, text.map(std::rc::Rc::from)), f);
    (!outside).then_some(r)
}

/// Runs `f` with every span serialized the same way, so that what's
/// written (and hashed) doesn't depend on where anything is.
pub fn hashing<R>(f: impl FnOnce() -> R) -> R {
    with_mode(Mode::Hash, f).0
}

/// The deepest a tree being loaded may nest ([`nest`]). Trees the parser
/// and checker make are far shallower; the compiler runs on a 1 GB stack.
pub const MAX_DEPTH: u32 = 20_000;

/// One level of a recursive tree being loaded: `None` past [`MAX_DEPTH`],
/// so a crafted file can't overflow the stack. The level ends when the
/// guard is dropped.
pub fn nest() -> Option<Nest> {
    let d = DEPTH.with(|d| d.get());
    if d >= MAX_DEPTH {
        return None;
    }
    DEPTH.with(|c| c.set(d + 1));
    Some(Nest(()))
}

/// A level of nesting ([`nest`]).
pub struct Nest(());

impl Drop for Nest {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

impl Serialize for Span {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mode = MODE.with(|m| m.borrow().clone());
        let rel = match mode {
            Some(Mode::Def(def)) => {
                (self.file == def.file && def.start <= self.start && self.end <= def.end)
                    .then(|| (self.start - def.start, self.end - def.start))
            }
            Some(Mode::File(file, _)) => (self.file == file).then_some((self.start, self.end)),
            Some(Mode::Hash) => Some((0, 0)),
            None => None,
        };
        let (a, b) = rel.unwrap_or_else(|| {
            OUTSIDE.with(|o| o.set(true));
            (0, 0)
        });
        (a, b).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Span, D::Error> {
        let (a, b) = <(u32, u32)>::deserialize(d)?;
        if a > b {
            return Err(D::Error::custom("a span that ends before it starts"));
        }
        let mode = MODE.with(|m| m.borrow().clone());
        match mode {
            Some(Mode::Def(def)) => {
                if b > def.end - def.start {
                    return Err(D::Error::custom("a span outside its definition"));
                }
                Ok(Span {
                    file: def.file,
                    start: def.start + a,
                    end: def.start + b,
                })
            }
            Some(Mode::File(file, text)) => {
                if let Some(t) = text
                    && !(t.is_char_boundary(a as usize) && t.is_char_boundary(b as usize))
                {
                    return Err(D::Error::custom("a span outside its file"));
                }
                Ok(Span {
                    file,
                    start: a,
                    end: b,
                })
            }
            Some(Mode::Hash) | None => Ok(Span {
                file: FileId(0),
                start: a,
                end: b,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_round_trip_in_each_mode() {
        let def = Span::new(FileId(3), 10, 50);
        let s = Span::new(FileId(3), 12, 20);
        let bytes = saving(def, || postcard::to_allocvec(&s).unwrap()).unwrap();
        let moved = Span::new(FileId(4), 100, 140);
        let back: Span = loading(moved, || postcard::from_bytes(&bytes).unwrap());
        assert_eq!(back, Span::new(FileId(4), 102, 110));
        // Outside the definition: the save fails.
        assert!(saving(def, || postcard::to_allocvec(&Span::new(FileId(3), 5, 6))).is_none());
        // A file's offsets, placed in another id and checked against text.
        let bytes = in_file(FileId(3), None, || postcard::to_allocvec(&s).unwrap()).unwrap();
        let text = "x".repeat(30);
        let back: Span = in_file(FileId(9), Some(&text), || {
            postcard::from_bytes(&bytes).unwrap()
        })
        .unwrap();
        assert_eq!(back, Span::new(FileId(9), 12, 20));
        let short = "x".repeat(15);
        assert!(
            in_file(FileId(9), Some(&short), || postcard::from_bytes::<Span>(
                &bytes
            ))
            .unwrap()
            .is_err()
        );
        // A span past its definition fails to load.
        let small = Span::new(FileId(4), 0, 5);
        assert!(loading(small, || postcard::from_bytes::<Span>(&bytes)).is_err());
        // Hashing ignores positions.
        let h1 = hashing(|| postcard::to_allocvec(&s).unwrap());
        let h2 = hashing(|| postcard::to_allocvec(&Span::new(FileId(1), 1, 2)).unwrap());
        assert_eq!(h1, h2);
    }

    #[test]
    fn nesting_is_bounded() {
        let mut guards = Vec::new();
        for _ in 0..MAX_DEPTH {
            guards.push(nest().unwrap());
        }
        assert!(nest().is_none());
        guards.pop();
        assert!(nest().is_some());
        guards.clear();
        assert_eq!(DEPTH.with(|d| d.get()), 0);
    }
}
