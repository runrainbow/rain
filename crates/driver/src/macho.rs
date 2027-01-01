//! Loading `rain dev`'s patches into a running program on macOS (arm64)
//! without `dlopen` (docs/dev.md, "Native dev mode"): the first `dlopen` of
//! any new library costs about 90 ms there while the system checks it,
//! and code written into the program's own memory isn't checked.
//!
//! This is a small static linker for the objects LLVM writes for Rain
//! code: it lays out a patch's sections in memory the program reserved
//! (code and constants in a `MAP_JIT` region, writable data in another,
//! within 4 GB of it), resolves symbols against the patch itself, earlier
//! patches, the program's own symbol table (thread-local descriptors
//! included) and, for the system's libraries, the program's `dlsym`, and
//! applies the relocations the backend uses. A panic unwinds through
//! patched code too (SPEC §7): the patch's FDEs (`__eh_frame`, which
//! functions with landing pads have) are relocated and loaded, each other
//! function's compact unwind entry (`__LD,__compact_unwind`, which a static
//! linker would turn into `__unwind_info`) becomes a DWARF FDE, and the
//! program registers them all with the system's unwinder
//! (`__register_frame`); the LSDAs (`__gcc_except_tab`) load with the code. Anything it doesn't know is an
//! error, and the driver falls back to linking a library and `dlopen`.

use std::collections::BTreeMap;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_SEGMENT_64: u32 = 0x19;
const LC_SYMTAB: u32 = 0x2;
const N_TYPE: u8 = 0x0e;
const N_SECT: u8 = 0x0e;
const N_STAB: u8 = 0xe0;
const S_ZEROFILL: u32 = 1;
const S_MOD_INIT_FUNC_POINTERS: u32 = 9;
const S_THREAD_LOCAL_ZEROFILL: u32 = 0x12;

const UNSIGNED: u8 = 0;
const SUBTRACTOR: u8 = 1;
const BRANCH26: u8 = 2;
const PAGE21: u8 = 3;
const PAGEOFF12: u8 = 4;
const POINTER_TO_GOT: u8 = 7;
const GOT_LOAD_PAGE21: u8 = 5;
const GOT_LOAD_PAGEOFF12: u8 = 6;
const TLVP_LOAD_PAGE21: u8 = 8;
const TLVP_LOAD_PAGEOFF12: u8 = 9;
const ADDEND: u8 = 10;

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().expect("4 bytes")))
        .ok_or_else(|| "truncated object".to_string())
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, String> {
    b.get(at..at + 8)
        .map(|s| u64::from_le_bytes(s.try_into().expect("8 bytes")))
        .ok_or_else(|| "truncated object".to_string())
}

fn name16(b: &[u8], at: usize) -> Result<String, String> {
    let s = b.get(at..at + 16).ok_or("truncated object")?;
    let end = s.iter().position(|&c| c == 0).unwrap_or(16);
    Ok(String::from_utf8_lossy(&s[..end]).into_owned())
}

/// A section of a Mach-O file.
#[derive(Debug)]
struct Section {
    seg: String,
    name: String,
    addr: u64,
    size: u64,
    offset: u32,
    align: u32,
    reloff: u32,
    nreloc: u32,
    kind: u32,
}

/// A symbol table entry.
#[derive(Debug)]
struct Symbol {
    name: String,
    /// Its section (1-based), or 0 if undefined.
    sect: u8,
    value: u64,
    /// Visible to other files (`N_EXT`).
    external: bool,
    /// A weak definition (`N_WEAK_DEF`): the program's copy wins.
    weak: bool,
}

/// A Mach-O file's sections and symbols.
struct MachO<'a> {
    bytes: &'a [u8],
    sections: Vec<Section>,
    symbols: Vec<Symbol>,
}

fn parse(bytes: &[u8]) -> Result<MachO<'_>, String> {
    if u32_at(bytes, 0)? != MH_MAGIC_64 {
        return Err("not a 64-bit Mach-O file".into());
    }
    let ncmds = u32_at(bytes, 16)?;
    let mut at = 32usize;
    let mut sections = Vec::new();
    let mut symbols = Vec::new();
    for _ in 0..ncmds {
        let cmd = u32_at(bytes, at)?;
        let size = u32_at(bytes, at + 4)? as usize;
        match cmd {
            LC_SEGMENT_64 => {
                let nsects = u32_at(bytes, at + 64)?;
                for k in 0..nsects as usize {
                    let s = at + 72 + k * 80;
                    sections.push(Section {
                        name: name16(bytes, s)?,
                        seg: name16(bytes, s + 16)?,
                        addr: u64_at(bytes, s + 32)?,
                        size: u64_at(bytes, s + 40)?,
                        offset: u32_at(bytes, s + 48)?,
                        align: u32_at(bytes, s + 52)?,
                        reloff: u32_at(bytes, s + 56)?,
                        nreloc: u32_at(bytes, s + 60)?,
                        kind: u32_at(bytes, s + 64)? & 0xff,
                    });
                }
            }
            LC_SYMTAB => {
                let symoff = u32_at(bytes, at + 8)? as usize;
                let nsyms = u32_at(bytes, at + 12)? as usize;
                let stroff = u32_at(bytes, at + 16)? as usize;
                for k in 0..nsyms {
                    let e = symoff + k * 16;
                    let strx = u32_at(bytes, e)? as usize;
                    let ty = *bytes.get(e + 4).ok_or("truncated object")?;
                    let sect = *bytes.get(e + 5).ok_or("truncated object")?;
                    let desc = u16::from_le_bytes(
                        bytes
                            .get(e + 6..e + 8)
                            .ok_or("truncated object")?
                            .try_into()
                            .expect("2"),
                    );
                    let value = u64_at(bytes, e + 8)?;
                    let start = stroff + strx;
                    let end = bytes[start..]
                        .iter()
                        .position(|&c| c == 0)
                        .map(|n| start + n)
                        .ok_or("truncated object")?;
                    let name = String::from_utf8_lossy(&bytes[start..end]).into_owned();
                    let defined = ty & N_STAB == 0 && ty & N_TYPE == N_SECT;
                    symbols.push(Symbol {
                        name,
                        sect: if defined { sect } else { 0 },
                        value,
                        external: ty & 0x01 != 0,
                        weak: desc & 0x0080 != 0,
                    });
                }
            }
            _ => {}
        }
        at += size;
    }
    Ok(MachO {
        bytes,
        sections,
        symbols,
    })
}

/// The defined symbols of a linked program (`MH_EXECUTE`), by name, at
/// their addresses in the file (add the slide), and the file's base.
pub struct Program {
    symbols: BTreeMap<String, u64>,
    /// The `__TEXT` segment's address in the file: where
    /// `_mh_execute_header` is before the slide.
    pub base: u64,
}

/// Reads a program's symbol table.
pub fn program(bytes: &[u8]) -> Result<Program, String> {
    let m = parse(bytes)?;
    let mut symbols = BTreeMap::new();
    for s in m.symbols {
        if s.sect != 0 {
            symbols.entry(s.name).or_insert(s.value);
        }
    }
    let base = *symbols
        .get("__mh_execute_header")
        .ok_or("the program has no `__mh_execute_header`")?;
    Ok(Program { symbols, base })
}

/// What the running program offers a patch.
pub struct Target<'a> {
    pub program: &'a Program,
    /// Where `_mh_execute_header` is in the running program.
    pub loaded_base: u64,
    /// Symbols earlier patches defined, at their loaded addresses.
    pub patches: &'a BTreeMap<String, u64>,
    /// Where this patch's code and constants go (in the `MAP_JIT`
    /// region), and its writable data.
    pub text_at: u64,
    pub data_at: u64,
}

/// A patch laid out and relocated, ready to copy into the program.
pub struct Image {
    /// Bytes for `text_at` (code, constants, GOT, stubs).
    pub text: Vec<u8>,
    /// Bytes for `data_at`.
    pub data: Vec<u8>,
    /// The patch's global symbols, at their loaded addresses.
    pub defined: BTreeMap<String, u64>,
    /// Constructors to call, in order, after copying.
    pub inits: Vec<u64>,
    /// The DWARF FDEs (in `data`, at their loaded addresses) to register
    /// with the unwinder before the constructors run.
    pub frames: Vec<u64>,
}

/// Which region a section goes in, if it's loaded.
#[derive(Clone, Copy, PartialEq)]
enum Region {
    Text,
    Data,
}

fn region(s: &Section) -> Option<Region> {
    match (s.seg.as_str(), s.name.as_str()) {
        // Read after relocating, to make FDEs from (see `unwind_frames`).
        ("__LD", "__compact_unwind") => Some(Region::Data),
        // FDEs for the functions compact unwind can't describe (those
        // with Rain's personality, LLVM's choice): registered as they are.
        (_, "__eh_frame") => Some(Region::Data),
        ("__DWARF", _) => None,
        _ if s.kind == S_MOD_INIT_FUNC_POINTERS => None,
        _ if s.kind == S_THREAD_LOCAL_ZEROFILL => None,
        ("__TEXT", _) => Some(Region::Text),
        ("__DATA" | "__DATA_CONST", "__const") => Some(Region::Text),
        ("__DATA" | "__DATA_CONST", _) => Some(Region::Data),
        _ => None,
    }
}

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// Lays out and relocates the object `obj` for `target`. Symbols it can't
/// find are listed, to look up in the running program (`dlsym`) and try
/// again with `extra`.
pub fn link(
    obj: &[u8],
    target: &Target,
    extra: &BTreeMap<String, u64>,
) -> Result<Result<Image, Vec<String>>, String> {
    let m = parse(obj)?;
    let slide = target.loaded_base.wrapping_sub(target.program.base);
    // Where each loaded section goes.
    let mut placed: Vec<Option<(Region, u64)>> = Vec::with_capacity(m.sections.len());
    let (mut text_len, mut data_len) = (0u64, 0u64);
    for s in &m.sections {
        match region(s) {
            Some(r) => {
                let a = 1u64 << s.align.min(12);
                let (len, base) = match r {
                    Region::Text => (&mut text_len, target.text_at),
                    Region::Data => (&mut data_len, target.data_at),
                };
                *len = align_up(*len, a);
                placed.push(Some((r, base + *len)));
                *len += s.size;
            }
            None => placed.push(None),
        }
    }
    // Symbols: where each defined one is now; what each undefined one
    // resolves to.
    let at_of = |sect: u8, value: u64| -> Option<u64> {
        let i = usize::from(sect).checked_sub(1)?;
        let (_, base) = placed.get(i).copied().flatten()?;
        Some(base + (value - m.sections[i].addr))
    };
    let elsewhere = |name: &str| -> Option<u64> {
        target.patches.get(name).copied().or_else(|| {
            target
                .program
                .symbols
                .get(name)
                .map(|v| v.wrapping_add(slide))
        })
    };
    // The patch's own definitions; a weak one (a shared vtable, whose
    // address identifies its type) is the program's if it has one.
    let mut defined = BTreeMap::new();
    let mut globals = BTreeMap::new();
    let mut missing = Vec::new();
    let mut sym_addr: Vec<Option<u64>> = Vec::with_capacity(m.symbols.len());
    for s in &m.symbols {
        if s.sect == 0 {
            sym_addr.push(None);
            continue;
        }
        let a = match (s.weak, elsewhere(&s.name)) {
            (true, Some(a)) => Some(a),
            _ => {
                let a = at_of(s.sect, s.value);
                if let (Some(a), true) = (a, s.external) {
                    globals.insert(s.name.clone(), a);
                }
                a
            }
        };
        if let (Some(a), true) = (a, s.external) {
            defined.insert(s.name.clone(), a);
        }
        sym_addr.push(a);
    }
    for (i, s) in m.symbols.iter().enumerate() {
        if s.sect != 0 || s.name.is_empty() {
            continue;
        }
        let a = defined
            .get(&s.name)
            .copied()
            .or_else(|| elsewhere(&s.name))
            .or_else(|| extra.get(&s.name).copied());
        match a {
            Some(a) => sym_addr[i] = Some(a),
            None => missing.push(s.name.clone()),
        }
    }
    if !missing.is_empty() {
        missing.sort();
        missing.dedup();
        return Ok(Err(missing));
    }
    // Copy the sections in.
    let mut text = vec![0u8; text_len as usize];
    let mut data = vec![0u8; data_len as usize];
    for (s, p) in m.sections.iter().zip(&placed) {
        let Some((r, base)) = p else { continue };
        if s.kind == S_ZEROFILL {
            continue;
        }
        let src = m
            .bytes
            .get(s.offset as usize..(s.offset as u64 + s.size) as usize)
            .ok_or("truncated section")?;
        let (buf, start) = match r {
            Region::Text => (&mut text, base - target.text_at),
            Region::Data => (&mut data, base - target.data_at),
        };
        buf[start as usize..(start + s.size) as usize].copy_from_slice(src);
    }
    // GOT entries and call stubs go after the patch's text.
    let mut got: BTreeMap<u64, u64> = BTreeMap::new();
    let mut stubs: BTreeMap<u64, u64> = BTreeMap::new();
    let mut extra_text: Vec<u8> = Vec::new();
    let tail = align_up(text_len, 16);
    let new_slot = |extra_text: &mut Vec<u8>, bytes: &[u8]| -> u64 {
        let at = target.text_at + tail + extra_text.len() as u64;
        extra_text.extend_from_slice(bytes);
        at
    };
    let mut inits = Vec::new();
    for (si, s) in m.sections.iter().enumerate() {
        let loaded = placed[si];
        let is_init = s.kind == S_MOD_INIT_FUNC_POINTERS;
        if loaded.is_none() && !is_init {
            continue;
        }
        let mut addend: i64 = 0;
        let mut subtrahend: Option<u64> = None;
        for k in 0..s.nreloc as usize {
            let e = s.reloff as usize + k * 8;
            let r_address = u32_at(m.bytes, e)? as u64;
            let word = u32_at(m.bytes, e + 4)?;
            let symnum = (word & 0x00ff_ffff) as usize;
            let pcrel = (word >> 24) & 1 == 1;
            let length = (word >> 25) & 3;
            let external = (word >> 27) & 1 == 1;
            let ty = (word >> 28) as u8;
            let _ = pcrel;
            if ty == ADDEND {
                // A 24-bit signed addend for the next relocation.
                addend = ((symnum as i64) << 40) >> 40;
                continue;
            }
            let target_of = |sym_addr: &[Option<u64>]| -> Result<u64, String> {
                if external {
                    sym_addr
                        .get(symnum)
                        .copied()
                        .flatten()
                        .ok_or_else(|| format!("symbol {symnum} of the patch isn't loaded"))
                } else {
                    Err("a section-relative relocation where a symbol was expected".into())
                }
            };
            // The fixup's place in our buffers, and its address.
            let off_in = s.offset as u64 + r_address;
            let raw = m
                .bytes
                .get(off_in as usize..off_in as usize + if length == 3 { 8 } else { 4 })
                .ok_or("relocation outside its section")?;
            if is_init {
                // A constructor pointer: what it points at.
                if ty != UNSIGNED || length != 3 {
                    return Err("unexpected relocation in __mod_init_func".into());
                }
                let a = if external {
                    target_of(&sym_addr)?
                } else {
                    let content = u64::from_le_bytes(raw.try_into().expect("8 bytes"));
                    section_relative(&m, &placed, symnum, content)?
                };
                inits.push(a);
                continue;
            }
            let (r, base) = loaded.expect("loaded");
            let place = base + r_address;
            let buf = match r {
                Region::Text => &mut text,
                Region::Data => &mut data,
            };
            let at = (place
                - match r {
                    Region::Text => target.text_at,
                    Region::Data => target.data_at,
                }) as usize;
            match ty {
                SUBTRACTOR => {
                    subtrahend = Some(target_of(&sym_addr)?);
                    continue;
                }
                UNSIGNED => {
                    let content = if length == 3 {
                        u64::from_le_bytes(raw.try_into().expect("8 bytes"))
                    } else {
                        u64::from(u32::from_le_bytes(raw.try_into().expect("4 bytes")))
                    };
                    let mut v = if external {
                        target_of(&sym_addr)?.wrapping_add(content)
                    } else {
                        section_relative(&m, &placed, symnum, content)?
                    };
                    if let Some(sub) = subtrahend.take() {
                        v = v.wrapping_sub(sub);
                        if !external {
                            return Err("a subtractor pair with a section-relative half".into());
                        }
                    }
                    match length {
                        3 => buf[at..at + 8].copy_from_slice(&v.to_le_bytes()),
                        2 => buf[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes()),
                        _ => return Err("an unsigned relocation of an odd size".into()),
                    }
                }
                BRANCH26 => {
                    let mut dest = target_of(&sym_addr)?.wrapping_add(addend as u64);
                    let reach = |d: u64| {
                        let delta = d.wrapping_sub(place) as i64;
                        (-(1i64 << 27)..(1i64 << 27)).contains(&delta)
                    };
                    if !reach(dest) {
                        // Too far (code in the program): through a stub
                        // that jumps anywhere.
                        dest = *stubs.entry(dest).or_insert_with(|| {
                            let mut b = Vec::with_capacity(16);
                            b.extend_from_slice(&0x5800_0050u32.to_le_bytes()); // ldr x16, #8
                            b.extend_from_slice(&0xd61f_0200u32.to_le_bytes()); // br x16
                            b.extend_from_slice(&dest.to_le_bytes());
                            new_slot(&mut extra_text, &b)
                        });
                    }
                    let delta = dest.wrapping_sub(place) as i64;
                    let insn = u32::from_le_bytes(buf[at..at + 4].try_into().expect("4"));
                    let insn = (insn & 0xfc00_0000) | (((delta >> 2) as u32) & 0x03ff_ffff);
                    buf[at..at + 4].copy_from_slice(&insn.to_le_bytes());
                }
                PAGE21 | GOT_LOAD_PAGE21 | TLVP_LOAD_PAGE21 => {
                    let mut dest = target_of(&sym_addr)?.wrapping_add(addend as u64);
                    if ty != PAGE21 {
                        // A pointer to the symbol (a thread-local's
                        // descriptor for TLVP), loaded from a GOT entry.
                        dest = *got
                            .entry(dest)
                            .or_insert_with(|| new_slot(&mut extra_text, &dest.to_le_bytes()));
                    }
                    let pages = ((dest & !0xfff) as i64 - (place & !0xfff) as i64) >> 12;
                    if !(-(1i64 << 20)..(1i64 << 20)).contains(&pages) {
                        return Err("a page reference out of range (over 4 GB away)".into());
                    }
                    let insn = u32::from_le_bytes(buf[at..at + 4].try_into().expect("4"));
                    let lo = (pages as u32 & 3) << 29;
                    let hi = ((pages as u32 >> 2) & 0x7ffff) << 5;
                    let insn = (insn & 0x9f00_001f) | lo | hi;
                    buf[at..at + 4].copy_from_slice(&insn.to_le_bytes());
                }
                PAGEOFF12 | GOT_LOAD_PAGEOFF12 | TLVP_LOAD_PAGEOFF12 => {
                    let mut dest = target_of(&sym_addr)?.wrapping_add(addend as u64);
                    if ty != PAGEOFF12 {
                        dest = *got
                            .entry(dest)
                            .or_insert_with(|| new_slot(&mut extra_text, &dest.to_le_bytes()));
                    }
                    let insn = u32::from_le_bytes(buf[at..at + 4].try_into().expect("4"));
                    // Loads and stores scale the offset by their size.
                    let mut scale = 0;
                    if insn & 0x3b00_0000 == 0x3900_0000 {
                        scale = insn >> 30;
                        if scale == 0 && insn & 0x0480_0000 == 0x0480_0000 {
                            scale = 4;
                        }
                    }
                    let off = (dest & 0xfff) as u32;
                    if off & ((1 << scale) - 1) != 0 {
                        return Err("a misaligned page offset".into());
                    }
                    let insn = (insn & 0xffc0_03ff) | (((off >> scale) & 0xfff) << 10);
                    buf[at..at + 4].copy_from_slice(&insn.to_le_bytes());
                }
                POINTER_TO_GOT => {
                    // A CIE's personality: a 32-bit offset to a GOT entry
                    // holding its address.
                    if length != 2 {
                        return Err("a pointer-to-GOT relocation of an odd size".into());
                    }
                    let dest = target_of(&sym_addr)?;
                    let slot = *got
                        .entry(dest)
                        .or_insert_with(|| new_slot(&mut extra_text, &dest.to_le_bytes()));
                    let v = slot.wrapping_sub(place) as i64;
                    if i32::try_from(v).is_err() {
                        return Err("a GOT entry out of range".into());
                    }
                    buf[at..at + 4].copy_from_slice(&(v as i32).to_le_bytes());
                }
                other => return Err(format!("relocation type {other} isn't supported")),
            }
            addend = 0;
        }
    }
    // GOT entries and stubs live after the sections.
    if !extra_text.is_empty() {
        text.resize(tail as usize, 0);
        text.extend_from_slice(&extra_text);
    }
    // FDEs for the unwinder: the object's own (`__eh_frame`, relocated),
    // and ones made from its compact unwind entries, after the data.
    let mut frames = Vec::new();
    for (s, p) in m.sections.iter().zip(&placed) {
        if let (Some((Region::Data, base)), "__eh_frame") = (p, s.name.as_str()) {
            let at = (base - target.data_at) as usize;
            let mut k = 0usize;
            while k + 8 <= s.size as usize {
                let len = u32_at(&data, at + k)? as usize;
                if len == 0 || len == 0xffff_ffff {
                    break;
                }
                if u32_at(&data, at + k + 4)? != 0 {
                    frames.push(base + k as u64);
                }
                k += 4 + len;
            }
        }
    }
    for (s, p) in m.sections.iter().zip(&placed) {
        if let (Some((Region::Data, base)), "__compact_unwind") = (p, s.name.as_str()) {
            let at = (base - target.data_at) as usize;
            let entries = data[at..at + s.size as usize].to_vec();
            unwind_frames(&entries, &mut data, target.data_at, &mut frames)?;
        }
    }
    // Only the patch's own global symbols matter to later patches; local
    // ones (`l_.str`) can repeat.
    Ok(Ok(Image {
        text,
        data,
        defined: globals,
        inits,
        frames,
    }))
}

const UNWIND_MODE_MASK: u32 = 0x0f00_0000;
const UNWIND_MODE_FRAMELESS: u32 = 0x0200_0000;
const UNWIND_MODE_DWARF: u32 = 0x0300_0000;
const UNWIND_MODE_FRAME: u32 = 0x0400_0000;

fn uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// Pads a CIE or FDE (from `start`, its length field) to 8 bytes with
/// `DW_CFA_nop`s and writes its length.
fn close_entry(out: &mut Vec<u8>, start: usize) {
    while !(out.len() - start).is_multiple_of(8) {
        out.push(0);
    }
    let len = (out.len() - start - 4) as u32;
    out[start..start + 4].copy_from_slice(&len.to_le_bytes());
}

/// Turns relocated compact unwind entries (32 bytes each: the function's
/// address, its length, its encoding, its personality and its LSDA) into
/// DWARF CIEs and FDEs appended to `data` (loaded at `data_at`), listing
/// each FDE's address in `frames`. A function with a frame (arm64 frame
/// mode: `fp` and `lr` saved at the frame pointer, the callee-saved pairs
/// the encoding names below it, as libunwind reads them) gets an FDE
/// valid at its calls, which is all unwinding needs. A frameless function
/// calls nothing, so no panic passes through it; one compact unwind can't
/// describe (DWARF mode: every function with a landing pad, since LLVM
/// gives compact entries only to C++'s and Objective-C's personalities)
/// has an FDE of its own in `__eh_frame`.
fn unwind_frames(
    entries: &[u8],
    data: &mut Vec<u8>,
    data_at: u64,
    frames: &mut Vec<u64>,
) -> Result<(), String> {
    // One CIE per personality (0: none).
    let mut cies: BTreeMap<u64, usize> = BTreeMap::new();
    let mut out = std::mem::take(data);
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    for e in entries.as_chunks::<32>().0 {
        let start = u64_at(e, 0)?;
        let len = u64::from(u32_at(e, 8)?);
        let enc = u32_at(e, 12)?;
        let personality = u64_at(e, 16)?;
        let lsda = u64_at(e, 24)?;
        match enc & UNWIND_MODE_MASK {
            // A frameless function calls nothing, so no panic passes
            // through it; a DWARF one's FDE is in `__eh_frame`.
            0 | UNWIND_MODE_FRAMELESS | UNWIND_MODE_DWARF => continue,
            UNWIND_MODE_FRAME => {}
            m => return Err(format!("compact unwind mode {m:#x} isn't supported")),
        }
        let cie = match cies.get(&personality) {
            Some(&c) => c,
            None => {
                let c = out.len();
                out.extend_from_slice(&[0; 4]); // length
                out.extend_from_slice(&0u32.to_le_bytes()); // CIE id
                out.push(1); // version
                if personality != 0 {
                    out.extend_from_slice(b"zPLR\0");
                } else {
                    out.extend_from_slice(b"zR\0");
                }
                uleb(&mut out, 1); // code alignment
                out.push(0x78); // data alignment: SLEB -8
                out.push(30); // return address: lr (x30)
                if personality != 0 {
                    // Personality (absolute), LSDA and FDE pointers absolute.
                    uleb(&mut out, 11);
                    out.push(0x00);
                    out.extend_from_slice(&personality.to_le_bytes());
                    out.push(0x00);
                    out.push(0x00);
                } else {
                    uleb(&mut out, 1);
                    out.push(0x00);
                }
                // DW_CFA_def_cfa sp, 0 (overridden by each FDE).
                out.extend_from_slice(&[0x0c, 31, 0]);
                close_entry(&mut out, c);
                cies.insert(personality, c);
                c
            }
        };
        let f = out.len();
        out.extend_from_slice(&[0; 4]); // length
        let cie_ptr = (f + 4 - cie) as u32;
        out.extend_from_slice(&cie_ptr.to_le_bytes());
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        if personality != 0 {
            uleb(&mut out, 8);
            out.extend_from_slice(&lsda.to_le_bytes());
        } else {
            uleb(&mut out, 0);
        }
        // The CFA is fp + 16; lr at CFA - 8, fp at CFA - 16, then each
        // saved pair below them, first register first.
        out.extend_from_slice(&[0x0c, 29, 16]);
        out.extend_from_slice(&[0x80 | 30, 1, 0x80 | 29, 2]);
        let mut slot = 3u64;
        for (bit, first) in [(0x1, 19u64), (0x2, 21), (0x4, 23), (0x8, 25), (0x10, 27)] {
            if enc & bit != 0 {
                for r in [first, first + 1] {
                    out.push(0x80 | r as u8);
                    uleb(&mut out, slot);
                    slot += 1;
                }
            }
        }
        // d8..d15 are DWARF registers 72..79: DW_CFA_offset_extended.
        for (bit, first) in [(0x100, 72u64), (0x200, 74), (0x400, 76), (0x800, 78)] {
            if enc & bit != 0 {
                for r in [first, first + 1] {
                    out.push(0x05);
                    uleb(&mut out, r);
                    uleb(&mut out, slot);
                    slot += 1;
                }
            }
        }
        close_entry(&mut out, f);
        frames.push(data_at + f as u64);
    }
    // A zero length ends the section, for unwinders that walk it.
    out.extend_from_slice(&[0; 4]);
    *data = out;
    Ok(())
}

/// Where a section-relative pointer (`content`, an address in the object)
/// points once loaded: `sect` is the 1-based section it's in.
fn section_relative(
    m: &MachO,
    placed: &[Option<(Region, u64)>],
    sect: usize,
    content: u64,
) -> Result<u64, String> {
    let i = sect.checked_sub(1).ok_or("bad section number")?;
    let s = m.sections.get(i).ok_or("bad section number")?;
    let (_, base) = placed
        .get(i)
        .copied()
        .flatten()
        .ok_or_else(|| format!("a pointer into {},{}, which isn't loaded", s.seg, s.name))?;
    Ok(base + (content - s.addr))
}
