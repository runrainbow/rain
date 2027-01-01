//! `GET /inspect` on a native dev build (docs/dev.md): the program is
//! stopped at its safe points, and its fibers, frames and locals are read
//! from its memory and written like `@[Derive(Debug)]`'s `inspect` (as the
//! interpreter wrote them, until it was removed).
//!
//! A dev build made for `rain dev --api` (`codegen::Options::inspect`)
//! keeps, for each frame, a table in its fiber's call stack: the function's
//! id, the address of each named local (`codegen::inspect_locals`), and the
//! address of a byte per local that's set once it's assigned.
//! Values are laid out as `codegen::layout` says; an interface value's
//! vtable ends with its index in the program's vtables.

use rain_codegen_llvm as codegen;
use rain_codegen_llvm::layout;
use rain_diagnostics::{SourceMap, Span};
use rain_mir::{FnId, Prim, Program, Ty};

/// A fiber and its frames, innermost last.
#[derive(Debug)]
pub struct FiberInfo {
    /// Its index; 0 is `main`'s.
    pub id: usize,
    /// `running`, `ready`, `waiting` or `done`.
    pub state: &'static str,
    /// Its frames, outermost first.
    pub frames: Vec<FrameInfo>,
}

/// A frame of a stopped program.
#[derive(Debug)]
pub struct FrameInfo {
    /// The frame's id, for an eval (`/eval`'s `frame`).
    pub id: usize,
    /// The function it runs.
    pub function: String,
    /// The statement it's at.
    pub span: Span,
    /// Its named locals that hold a value.
    pub locals: Vec<LocalInfo>,
}

/// A local and its value.
#[derive(Debug)]
pub struct LocalInfo {
    /// Its name.
    pub name: String,
    /// Its type as Rain code, if it can be written (an eval can take it).
    pub ty: Option<String>,
    /// The value, written like `@[Derive(Debug)]`'s `inspect`.
    pub value: String,
}

/// A type as Rain code: `Array(String)`, `Int64?`, `Shared(Counter)`.
/// `None` for types a program can't name (a proc's captures, a scope).
pub fn type_syntax(p: &Program, t: &Ty) -> Option<String> {
    Some(match t {
        Ty::Prim(pr) => pr.name().to_string(),
        Ty::Struct(s) => {
            let name = &p.structs[*s as usize].name;
            if name.ends_with(" env") {
                return None;
            }
            name.clone()
        }
        Ty::Union(ms) => {
            let parts: Option<Vec<String>> = ms.iter().map(|m| type_syntax(p, m)).collect();
            let parts = parts?;
            if parts.len() == 2 && parts[1] == "Nil" {
                format!("{}?", parts[0])
            } else {
                parts.join(" | ")
            }
        }
        Ty::Array(e) => format!("Array({})", type_syntax(p, e)?),
        Ty::Shared(e) => format!("Shared({})", type_syntax(p, e)?),
        Ty::Weak(e) => format!("Weak({})", type_syntax(p, e)?),
        Ty::Atomic(e) => format!("Atomic({})", type_syntax(p, e)?),
        Ty::Fiber(e) => format!("Fiber({})", type_syntax(p, e)?),
        Ty::Ptr(e) => format!("{}*", type_syntax(p, e)?),
        Ty::StaticArray(e, Some(n)) => format!("StaticArray({}, {n})", type_syntax(p, e)?),
        Ty::Dyn(d) => {
            let name = &p.dyns[*d as usize].name;
            if name.contains("->") {
                return None;
            }
            name.clone()
        }
        Ty::Arena => "Arena".into(),
        Ty::Lock => "Lock".into(),
        _ => return None,
    })
}

/// A string as `String#inspect` writes it (std/alloc/string.rn):
/// quoted, with escapes for quotes, backslashes, `#{` and control
/// characters.
pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' if chars.peek() == Some(&'{') => out.push_str("\\#"),
            c => out.push_str(&escape_char(c, '"')),
        }
    }
    out.push('"');
    out
}

/// One character as `inspect` escapes it inside `quote` quotes.
pub fn escape_char(c: char, quote: char) -> String {
    match c {
        '\\' => "\\\\".into(),
        '\n' => "\\n".into(),
        '\t' => "\\t".into(),
        '\r' => "\\r".into(),
        '\x1b' => "\\e".into(),
        '\x0c' => "\\f".into(),
        '\x0b' => "\\v".into(),
        '\x08' => "\\b".into(),
        '\x07' => "\\a".into(),
        c if c == quote => format!("\\{c}"),
        c if (c as u32) < 0x20 || c as u32 == 0x7F => format!("\\u{:04X}", c as u32),
        c => c.to_string(),
    }
}

/// Reads the running program's memory.
pub type Read<'a> = dyn FnMut(u64, usize) -> Result<Vec<u8>, String> + 'a;

/// A fiber as the runtime lists it (`fibers`).
pub struct Fiber {
    pub id: i64,
    pub state: String,
    pub depth: u64,
    pub stack: u64,
}

/// Parses the runtime's `fibers` answer: `ID:STATE:DEPTH:STACK ...`.
pub fn parse_fibers(answer: &str) -> Vec<Fiber> {
    answer
        .split(' ')
        .filter_map(|w| {
            let mut parts = w.split(':');
            Some(Fiber {
                id: parts.next()?.parse().ok()?,
                state: parts.next()?.to_string(),
                depth: parts.next()?.parse().ok()?,
                stack: parts.next()?.parse().ok()?,
            })
        })
        .collect()
}

fn word(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().expect("8 bytes")))
}

/// A NUL-terminated string at `addr`.
fn c_string(read: &mut Read, addr: u64) -> Result<String, String> {
    if addr == 0 {
        return Ok(String::new());
    }
    let mut out = Vec::new();
    let mut at = addr;
    loop {
        // Short reads, so one never runs past the end of a mapping.
        let chunk = read(at, 64 - (at % 64) as usize)?;
        if let Some(n) = chunk.iter().position(|&c| c == 0) {
            out.extend_from_slice(&chunk[..n]);
            return Ok(String::from_utf8_lossy(&out).into_owned());
        }
        out.extend_from_slice(&chunk);
        at += chunk.len() as u64;
        if out.len() > 1 << 16 {
            return Err("an unterminated string".into());
        }
    }
}

/// A frame found by [`inspect`]: its table's address and function, for
/// an eval to read its locals.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub table: u64,
    pub func: FnId,
}

/// The fibers, frames and locals of a stopped program; `frames` gets each
/// frame's table, at its id.
pub fn inspect(
    p: &Program,
    map: &SourceMap,
    fibers: &[Fiber],
    read: &mut Read,
    frames: &mut Vec<Frame>,
) -> Result<Vec<FiberInfo>, String> {
    let mut out = Vec::new();
    for fib in fibers {
        let mut info = FiberInfo {
            id: fib.id.max(0) as usize,
            state: match fib.state.as_str() {
                "stopped" => "stopped",
                "ready" => "ready",
                "waiting" => "waiting",
                _ => "running",
            },
            frames: Vec::new(),
        };
        let depth = fib.depth.min(codegen::FRAME_TABLES - 1) as usize;
        if depth > 0 && fib.stack != 0 {
            let sites = read(fib.stack, depth * 8)?;
            let tables = read(fib.stack + codegen::FRAME_TABLES * 8, depth * 8)?;
            for k in 0..depth {
                let (site, table) = (word(&sites, k * 8), word(&tables, k * 8));
                if table == 0 {
                    continue;
                }
                let id = word(&read(table, 8)?, 0);
                let Some(f) = p.funcs.get(id as usize) else {
                    continue;
                };
                let span = site_span(map, read, site, f.span)?.unwrap_or(f.span);
                let names = codegen::inspect_locals(f);
                // The addresses, then where the bytes saying which are
                // assigned are.
                let addrs = read(table + 8, (names.len() + 1) * 8)?;
                let set = match word(&addrs, names.len() * 8) {
                    _ if names.is_empty() => Vec::new(),
                    0 => vec![1; names.len()],
                    at => read(at, names.len())?,
                };
                let mut locals = Vec::new();
                for (j, &l) in names.iter().enumerate() {
                    let d = &f.locals[l];
                    // Not assigned yet: left out.
                    if set.get(j) == Some(&0) {
                        continue;
                    }
                    let at = word(&addrs, j * 8);
                    let Some(value) = shown(p, read, at, &d.ty)? else {
                        continue;
                    };
                    let name = d.name.clone().unwrap_or_default();
                    // A later local with the same name (a new binding) wins.
                    locals.retain(|x: &LocalInfo| x.name != name);
                    locals.push(LocalInfo {
                        name,
                        ty: type_syntax(p, &d.ty),
                        value,
                    });
                }
                info.frames.push(FrameInfo {
                    id: frames.len(),
                    function: rain_mir::hotswap::describe(p, id as usize),
                    span,
                    locals,
                });
                frames.push(Frame {
                    table,
                    func: FnId(id as u32),
                });
            }
        }
        if !info.frames.is_empty() {
            out.push(info);
        }
    }
    Ok(out)
}

/// Whether a frame with this table is still on some fiber's call stack.
pub fn frame_alive(fibers: &[Fiber], read: &mut Read, table: u64) -> Result<bool, String> {
    for fib in fibers {
        let depth = fib.depth.min(codegen::FRAME_TABLES - 1) as usize;
        if depth == 0 || fib.stack == 0 {
            continue;
        }
        let tables = read(fib.stack + codegen::FRAME_TABLES * 8, depth * 8)?;
        if (0..depth).any(|k| word(&tables, k * 8) == table) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Where a site record (runtime/rain_rt.c, `RainSite`) points, in the
/// function `owner` is the span of: a record with a key counts from the
/// function's start (docs/dev.md, "Panic positions").
fn site_span(
    map: &SourceMap,
    read: &mut Read,
    site: u64,
    owner: Span,
) -> Result<Option<Span>, String> {
    if site == 0 {
        return Ok(None);
    }
    let rec = read(site, 104)?;
    let file = c_string(read, word(&rec, 8))?;
    let (start, end) = (word(&rec, 16) as usize, word(&rec, 24) as usize);
    let Some(id) = map.find(&file) else {
        return Ok(None);
    };
    let shift = if word(&rec, 96) != 0 && id == owner.file {
        owner.start as usize
    } else {
        0
    };
    Ok(Some(Span::new(id, shift + start, shift + end)))
}

/// A local's value as text, or `None` for one that holds nothing (a class
/// or interface value that's moved out or not made yet).
fn shown(p: &Program, read: &mut Read, at: u64, ty: &Ty) -> Result<Option<String>, String> {
    if at == 0 {
        return Ok(None);
    }
    let empty = match ty {
        Ty::Struct(s) if p.structs[*s as usize].heap => word(&read(at, 8)?, 0) == 0,
        Ty::Dyn(_) => word(&read(at, 16)?, 0) == 0,
        _ => false,
    };
    if empty {
        return Ok(None);
    }
    render(p, read, at, ty, 0).map(Some)
}

/// The value of type `ty` at `at`, written like `@[Derive(Debug)]`'s
/// `inspect` (the interpreter's `render`).
pub fn render(
    p: &Program,
    read: &mut Read,
    at: u64,
    ty: &Ty,
    depth: usize,
) -> Result<String, String> {
    if depth > 8 {
        return Ok("...".into());
    }
    let int = |read: &mut Read, size: usize, signed: bool| -> Result<String, String> {
        let b = read(at, size)?;
        let mut v = [0u8; 8];
        v[..size].copy_from_slice(&b);
        let u = u64::from_le_bytes(v);
        Ok(if signed {
            let shift = 64 - 8 * size as u32;
            (((u << shift) as i64) >> shift).to_string()
        } else {
            u.to_string()
        })
    };
    Ok(match ty {
        Ty::Prim(pr) => match pr {
            Prim::Int8 => int(read, 1, true)?,
            Prim::Int16 => int(read, 2, true)?,
            Prim::Int32 => int(read, 4, true)?,
            Prim::Int64 => int(read, 8, true)?,
            Prim::UInt8 => int(read, 1, false)?,
            Prim::UInt16 => int(read, 2, false)?,
            Prim::UInt32 => int(read, 4, false)?,
            Prim::UInt64 => int(read, 8, false)?,
            Prim::Bool => (read(at, 1)?[0] & 1 == 1).to_string(),
            Prim::Char => {
                let b = read(at, 4)?;
                let c = char::from_u32(u32::from_le_bytes(b[..4].try_into().expect("4")))
                    .unwrap_or('\u{fffd}');
                format!("'{}'", escape_char(c, '\''))
            }
            Prim::Float64 => {
                let b = read(at, 8)?;
                crate::float::to_s(f64::from_le_bytes(b[..8].try_into().expect("8")))
            }
            Prim::Float32 => {
                let b = read(at, 4)?;
                crate::float::to_s32(f32::from_le_bytes(b[..4].try_into().expect("4")))
            }
            Prim::Nil => "nil".into(),
            Prim::String => {
                let h = read(at, 24)?;
                let (ptr, len) = (word(&h, 0), word(&h, 8) as usize);
                let text = if len == 0 || ptr == 0 {
                    String::new()
                } else {
                    String::from_utf8_lossy(&read(ptr, len.min(1 << 20))?).into_owned()
                };
                quote(&text)
            }
        },
        Ty::Struct(s) => {
            let def = &p.structs[*s as usize];
            let body = if def.heap {
                let ptr = word(&read(at, 8)?, 0);
                if ptr == 0 {
                    return Ok("(no value)".into());
                }
                ptr
            } else {
                at
            };
            let offsets = layout::field_offsets(p, *s, 8);
            let mut parts = Vec::new();
            for ((n, t), off) in def.fields.iter().zip(offsets) {
                parts.push(format!(
                    "{n}: {}",
                    render(p, read, body + off, t, depth + 1)?
                ));
            }
            format!("{}({})", def.name, parts.join(", "))
        }
        Ty::Union(ms) => {
            let tag = u32::from_le_bytes(read(at, 4)?[..4].try_into().expect("4")) as usize;
            match ms.get(tag) {
                Some(t) => render(p, read, at + 8, t, depth)?,
                None => "?".into(),
            }
        }
        Ty::Array(e) => {
            let h = read(at, 24)?;
            let (ptr, len) = (word(&h, 0), word(&h, 8));
            let size = layout::size_align(p, e, 8).0;
            let mut parts = Vec::new();
            for i in 0..len.min(50) {
                parts.push(render(p, read, ptr + i * size, e, depth + 1)?);
            }
            if len > 50 {
                parts.push(format!("... {} more", len - 50));
            }
            format!("[{}]", parts.join(", "))
        }
        Ty::Shared(t) => {
            let h = word(&read(at, 8)?, 0) & !1;
            if h == 0 {
                "Shared(freed)".into()
            } else {
                let v = h + layout::shared_value_offset(p, t, 8);
                format!("Shared({})", render(p, read, v, t, depth + 1)?)
            }
        }
        Ty::Weak(_) => "Weak(...)".into(),
        Ty::Dyn(d) => {
            let h = read(at, 16)?;
            let (value, vt) = (word(&h, 0), word(&h, 8));
            if value == 0 || vt == 0 {
                return Ok("(no value)".into());
            }
            let idx = word(&read(vt + codegen::vtable_index_offset(p, *d), 8)?, 0);
            match p.vtables.get(idx as usize) {
                Some(v) => render(p, read, value, &v.ty.clone(), depth)?,
                None => "?".into(),
            }
        }
        Ty::Fiber(_) => {
            let f = word(&read(at, 8)?, 0);
            if f == 0 {
                "Fiber(none)".into()
            } else {
                // `RainFiber`'s id, after its stack pointer and mapping.
                format!("Fiber(#{})", word(&read(f + 16, 8)?, 0))
            }
        }
        Ty::StaticArray(e, n) => {
            let n = n.unwrap_or(0);
            let size = layout::size_align(p, e, 8).0;
            let mut parts = Vec::new();
            for i in 0..n.min(50) {
                parts.push(render(p, read, at + i * size, e, depth + 1)?);
            }
            if n > 50 {
                parts.push(format!("... {} more", n - 50));
            }
            format!("StaticArray[{}]", parts.join(", "))
        }
        Ty::Scope => "Scope".into(),
        Ty::Guard => "Guard".into(),
        Ty::Lock => "Lock".into(),
        Ty::Arena => "Arena".into(),
        Ty::Atomic(t) if **t == Ty::Prim(Prim::Bool) => (read(at, 1)?[0] != 0).to_string(),
        Ty::Atomic(t) => render(p, read, at, t, depth)?,
        Ty::Ptr(_) => format!("0x{:x}", word(&read(at, 8)?, 0)),
        Ty::Param(_) => "?".into(),
    })
}
