//! The binary half of an interface file (docs/interfaces.md): what a
//! program that requires a drop loads instead of the drop's source.
//!
//! ```text
//! "RAINIFC" FORMAT                       8 bytes
//! header length (u32 LE), checksum (u64 LE), header (postcard)
//! then three sections, each: length (u64 LE), checksum (u64 LE), bytes
//!   trees     each file's declarations ([`crate::strip_file`]), postcard,
//!             spans as offsets in the file
//!   records   each function's check-cache record (text hash, the generic
//!             and yielding code it depends on, capabilities)
//!   bodies    each function's checked body ([`crate::NameIndex::encode`])
//! ```
//!
//! Reading treats the bytes as untrusted. Each part is checked against its
//! checksum before it's decoded, and decoding fails rather than panics on
//! anything malformed: lengths past the end, trees nested too deeply, spans
//! outside their file. A checksum guards against damage, not against a
//! file crafted to pass it; what a crafted file can still do is in
//! docs/interfaces.md, "Safety".

use rain_diagnostics::{FileId, span_codec};
use rain_syntax::ast;
use serde::{Deserialize, Serialize};

/// The format's version: the eighth byte. Bump it whenever what's written
/// changes.
/// 3: records keep what each function names (`refs`, the definition
/// index's dependencies).
pub const FORMAT: u8 = 3;

/// The first seven bytes.
pub const MAGIC: [u8; 7] = *b"RAINIFC";

/// The largest file read (a drop's interface is a few MB at most).
pub const MAX_SIZE: usize = 256 << 20;

/// What identifies the drop and what it was made from, read first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    /// The compiler build that wrote it (`cache::compiler_id`).
    pub compiler: String,
    /// The drop's name and namespace.
    pub drop: String,
    /// Its namespace (`Json` for `json`).
    pub namespace: String,
    /// A standard drop or the core library, embedded in the compiler.
    pub std: bool,
    /// The hash of every file's path and text, `rain.yml` included.
    pub source_hash: String,
    /// The hash of everything a dependent's check depends on: each file's
    /// declarations other drops can reach ([`crate::public_view`]) without
    /// positions, requires and embedded files, and the manifest.
    pub interface_hash: String,
    /// The same with every declaration, private ones included: what the
    /// drop's own records are keyed by.
    pub decl_hash: String,
    /// The hash of everything else: the bodies left out.
    pub body_hash: String,
    /// The hash of its `rain.yml`, if it has one.
    pub manifest_hash: Option<String>,
    /// Its files, entry first, in the order loading reaches them.
    pub files: Vec<FileMeta>,
    /// Every drop it depends on (transitively, the core library too), with
    /// the interface hash it was checked against.
    pub deps: Vec<(String, String)>,
    /// The fingerprint its records were made under: its own declarations'
    /// hash and its dependencies' interface hashes.
    pub fingerprint: String,
    /// Return, block and constant types its bodies inferred, hashed.
    pub inferred: String,
}

/// One of a drop's files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileMeta {
    /// Its path inside the drop's folder (`src/geo.rn`), or inside the
    /// compiler (`std/json/json.rn`).
    pub path: String,
    /// The hash of its text.
    pub text_hash: String,
}

/// A function's record, as `rain check`'s cache keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The hash of its text, `def` to `end`.
    pub hash: String,
    /// Generic and yielding functions it calls, by key.
    pub deps: Vec<String>,
    /// Generic functions whose instances its lowered code reaches, by key.
    pub insts: Vec<String>,
    /// Capabilities it uses, by name.
    pub caps: Vec<String>,
    /// Its first use of each: capability, start and end relative to the
    /// function's start, and what it calls.
    pub uses: Vec<(String, u32, u32, String)>,
    /// What its body names after name resolution (`f:KEY`, `t:drop|Type`,
    /// `c:drop|NAME`), for the definition index (docs/index.md). Shared,
    /// since a check copies records around.
    pub refs: Refs,
}

/// What a function names ([`Record::refs`]): shared, cheap to copy.
pub type Refs = std::rc::Rc<[std::rc::Rc<str>]>;

/// A saved body: its function's key, the text hash it was saved under,
/// and the body ([`crate::NameIndex::encode`]).
pub type SavedBody = (String, String, Vec<u8>);

/// Everything an interface file holds.
#[derive(Clone, Debug, Default)]
pub struct Contents {
    /// The header.
    pub header: Option<Header>,
    /// Each file's stripped tree, as [`encode_tree`] makes it.
    pub trees: Vec<Vec<u8>>,
    /// Each function's record, by key.
    pub records: Vec<(String, Record)>,
    /// Each function's checked body.
    pub bodies: Vec<SavedBody>,
}

/// A file's stripped tree, saved: `None` if a span in it lies in another
/// file.
pub fn encode_tree(tree: &ast::File, file: FileId) -> Option<Vec<u8>> {
    span_codec::in_file(file, None, || postcard::to_allocvec(tree).ok()).flatten()
}

/// The bytes of an interface file holding `c` (whose header must be set).
pub fn encode(c: &Contents) -> Option<Vec<u8>> {
    let header = postcard::to_allocvec(c.header.as_ref()?).ok()?;
    let mut out = Vec::with_capacity(header.len() + 64);
    out.extend_from_slice(&MAGIC);
    out.push(FORMAT);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(&header).to_le_bytes());
    out.extend_from_slice(&header);
    let sections = [
        postcard::to_allocvec(&c.trees).ok()?,
        postcard::to_allocvec(&c.records).ok()?,
        postcard::to_allocvec(&c.bodies).ok()?,
    ];
    for s in sections {
        out.extend_from_slice(&(s.len() as u64).to_le_bytes());
        out.extend_from_slice(&checksum(&s).to_le_bytes());
        out.extend_from_slice(&s);
    }
    Some(out)
}

/// A checksum of `bytes`: fast, to tell damage (a flipped bit, a file cut
/// short) from what was written.
pub fn checksum(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0x9e37_79b9_7f4a_7c15 ^ bytes.len() as u64;
    let (words, rest) = bytes.as_chunks::<8>();
    for c in words {
        let w = u64::from_le_bytes(*c);
        h = (h ^ w).wrapping_mul(0x0100_0000_01b3).rotate_left(29);
    }
    for &b in rest {
        h = (h ^ u64::from(b))
            .wrapping_mul(0x0100_0000_01b3)
            .rotate_left(29);
    }
    h ^ (h >> 31)
}

/// An interface file read and checked: its header, and its sections,
/// each decoded when asked for once its checksum matches.
pub struct File {
    /// The header.
    pub header: Header,
    bytes: Vec<u8>,
    /// Where each section's bytes are, and their checksum.
    sections: [(usize, usize, u64); 3],
}

fn take<'b>(b: &'b [u8], at: &mut usize, n: usize) -> Option<&'b [u8]> {
    let end = at.checked_add(n)?;
    let s = b.get(*at..end)?;
    *at = end;
    Some(s)
}

impl File {
    /// Reads an interface file: `None` if it isn't one of this format, its
    /// header is damaged, or a section runs past the end.
    pub fn read(bytes: Vec<u8>) -> Option<File> {
        if bytes.len() > MAX_SIZE || bytes.get(..7)? != MAGIC || *bytes.get(7)? != FORMAT {
            return None;
        }
        let mut at = 8;
        let n = u32::from_le_bytes(take(&bytes, &mut at, 4)?.try_into().ok()?) as usize;
        let sum = u64::from_le_bytes(take(&bytes, &mut at, 8)?.try_into().ok()?);
        let header = take(&bytes, &mut at, n)?;
        if checksum(header) != sum {
            return None;
        }
        let header: Header = postcard::from_bytes(header).ok()?;
        let mut sections = [(0, 0, 0); 3];
        for s in &mut sections {
            let n = u64::from_le_bytes(take(&bytes, &mut at, 8)?.try_into().ok()?);
            let sum = u64::from_le_bytes(take(&bytes, &mut at, 8)?.try_into().ok()?);
            let n = usize::try_from(n).ok()?;
            let start = at;
            take(&bytes, &mut at, n)?;
            *s = (start, n, sum);
        }
        if at != bytes.len() {
            return None;
        }
        Some(File {
            header,
            bytes,
            sections,
        })
    }

    /// Section `i`'s bytes, if they match their checksum.
    fn section(&self, i: usize) -> Option<&[u8]> {
        let (start, n, sum) = self.sections[i];
        let s = &self.bytes[start..start + n];
        (checksum(s) == sum).then_some(s)
    }

    /// Each file's saved tree, still encoded ([`File::tree`] decodes one).
    pub fn trees(&self) -> Option<Vec<Vec<u8>>> {
        postcard::from_bytes(self.section(0)?).ok()
    }

    /// The functions' records.
    pub fn records(&self) -> Option<Vec<(String, Record)>> {
        postcard::from_bytes(self.section(1)?).ok()
    }

    /// The saved bodies.
    pub fn bodies(&self) -> Option<Vec<SavedBody>> {
        postcard::from_bytes(self.section(2)?).ok()
    }
}

/// A saved tree for the file `file` whose text today is `text`: `None` if
/// it doesn't decode, or a span doesn't fit `text`.
pub fn decode_tree(bytes: &[u8], file: FileId, text: &str) -> Option<ast::File> {
    span_codec::in_file(file, Some(text), || {
        postcard::from_bytes::<ast::File>(bytes).ok()
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Contents {
        let parsed = rain_syntax::parse(FileId(2), "def f(x : Int64) : Int64\n  x + 1\nend\n");
        let tree = crate::strip_file(&parsed.file);
        Contents {
            header: Some(Header {
                compiler: "rain test".into(),
                drop: "geo".into(),
                namespace: "Geo".into(),
                std: false,
                source_hash: "s".into(),
                interface_hash: "i".into(),
                decl_hash: "d".into(),
                body_hash: "b".into(),
                manifest_hash: None,
                files: vec![FileMeta {
                    path: "src/geo.rn".into(),
                    text_hash: "t".into(),
                }],
                deps: vec![("core".into(), "c".into())],
                fingerprint: "f".into(),
                inferred: "n".into(),
            }),
            trees: vec![encode_tree(&tree, FileId(2)).unwrap()],
            records: vec![(
                "geo|f/1".into(),
                Record {
                    hash: "h".into(),
                    deps: vec![],
                    insts: vec![],
                    caps: vec![],
                    uses: vec![],
                    refs: vec![std::rc::Rc::from("t:core|Int64")].into(),
                },
            )],
            bodies: vec![("geo|f/1".into(), "h".into(), vec![1, 2, 3])],
        }
    }

    #[test]
    fn files_round_trip() {
        let c = sample();
        let bytes = encode(&c).unwrap();
        let f = File::read(bytes).unwrap();
        assert_eq!(Some(&f.header), c.header.as_ref());
        assert_eq!(f.records().unwrap(), c.records);
        assert_eq!(f.bodies().unwrap(), c.bodies);
        let trees = f.trees().unwrap();
        let text = "def f(x : Int64) : Int64\n  x + 1\nend\n";
        let tree = decode_tree(&trees[0], FileId(7), text).unwrap();
        let AK::Def(d) = &tree.items[0].kind else {
            panic!("not a def")
        };
        assert!(d.body.is_empty());
        assert_eq!(d.name.span.file, FileId(7));
        // Text too short for the spans.
        assert!(decode_tree(&trees[0], FileId(7), "def").is_none());
    }

    use rain_syntax::ast::ExprKind as AK;

    #[test]
    fn damage_is_noticed() {
        let bytes = encode(&sample()).unwrap();
        // Every truncation fails to read.
        for n in 0..bytes.len() {
            assert!(File::read(bytes[..n].to_vec()).is_none(), "cut at {n}");
        }
        // Every flipped byte fails to read, or fails its section's checksum.
        for i in 0..bytes.len() {
            let mut b = bytes.clone();
            b[i] ^= 0x20;
            if let Some(f) = File::read(b) {
                let all = f.trees().is_some() && f.records().is_some() && f.bodies().is_some();
                assert!(!all, "a flip at {i} went unnoticed");
            }
        }
        // Another format.
        let mut b = bytes.clone();
        b[7] = FORMAT + 1;
        assert!(File::read(b).is_none());
    }
}
