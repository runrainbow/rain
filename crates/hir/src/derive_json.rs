//! `@[Derive(Json)]` and `@[Derive(Yaml)]` (SPEC §11, §14): the methods
//! that write a struct as JSON (or YAML) and read it back, generated as
//! Rain source from the fields' types and parsed with every position at
//! the annotation, so a problem in them is reported there.
//!
//! For a struct `User` deriving `Json` the methods are:
//!
//! - `to_json(mut b : Json::Builder)`, `to_json : String` and
//!   `to_pretty_json : String`: an object with a key per field, in order;
//!   a nil field is left out.
//! - `self.from_json(text : String) : User | Json::ParseError` and
//!   `self.from_json_any(any : Json::Any) : User | Json::ParseError`: a
//!   missing key is an error unless the field is nilable or has a default;
//!   unknown keys are ignored.
//! - for JSON, `self.from_json_reader(mut r : Json::Reader) : User?`, which
//!   reads the fields straight from the text. `from_json` tries it first.
//!   It gives nil for anything but a plain success (an error, a key twice
//!   or written with an escape), and `from_json` then parses a tree and
//!   uses `from_json_any`: that path alone decides every error and every
//!   odd case.
//! - a private `self.json_read_FIELD(v : Json::Any)` per field, converting
//!   one value, and `self.json_field_FIELD(h)`, the field's value from the
//!   object or a "missing" error.
//!
//! Reading lends each value where it is in the parsed tree (`case` on the
//! `Any`, `if v = h[key]?`) rather than copying it out with `present`,
//! `read_array` or `read_object`: copying at every level made a recursive
//! type cost its depth times its size (security review 2026-11-04, H-47).
//!
//! `@[Json::Field(key: "name", ignore: true)]` renames or leaves out a
//! field (an ignored field needs a default or a nilable type).

use crate::collect::{Checker, Scope};
use crate::program::*;
use rain_diagnostics::codes::E0418;
use rain_diagnostics::{Diagnostic, Span};
use std::fmt::Write;

/// Which derive.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Yaml,
}

impl Format {
    /// The drop's namespace: `Json` or `Yaml`.
    fn ns(self) -> &'static str {
        match self {
            Format::Json => "Json",
            Format::Yaml => "Yaml",
        }
    }

    /// The `Any` member that holds an object: `Object` or `Hash`.
    fn object(self) -> &'static str {
        match self {
            Format::Json => "Object",
            Format::Yaml => "Hash",
        }
    }

    /// The method suffix: `json` or `yaml`.
    fn word(self) -> &'static str {
        match self {
            Format::Json => "json",
            Format::Yaml => "yaml",
        }
    }
}

/// What a field's type is, for writing and reading it.
#[derive(Clone, Debug)]
enum Kind {
    Str,
    /// An integer type, by name (`Int64`, `Int32`, `UInt8`, ...).
    Int(String),
    /// `Float64` (false) or `Float32` (true).
    Float(bool),
    Bool,
    /// The format's own `Any`.
    Any,
    Time,
    /// An enum whose members carry no data: its name and members.
    Enum(String, Vec<String>),
    /// `Array(T)`: the element and its type's source name.
    Array(Box<Kind>, String),
    /// `Hash(String, T)`: the value and its type's source name.
    Hash(Box<Kind>, String),
    /// `T?`: the inner kind and its source name.
    Nilable(Box<Kind>, String),
    /// `{A, B, ...}`: each value's kind, written and read as an array of
    /// exactly that many values.
    Tuple(Vec<Kind>),
    /// Another struct, read and written with its own methods, and whether
    /// this format's derive wrote them (so it has a `from_json_reader`).
    Struct(String, bool),
}

impl Checker<'_> {
    /// Adds the methods of `@[Derive(Json)]` or `@[Derive(Yaml)]` to `t`.
    pub(crate) fn derive_serial(&mut self, t: TypeId, f: Format, scope: Scope, span: Span) {
        let td = self.prog.ty(t);
        let tn = td.name.clone();
        let derive = match f {
            Format::Json => "Json",
            Format::Yaml => "Yaml",
        };
        if !td.params.is_empty() {
            self.err(
                Diagnostic::new(
                    &E0418,
                    format!("`@[Derive({derive})]` on the generic type {tn} isn't supported yet"),
                )
                .at(span),
            );
            return;
        }
        let short = tn.rsplit("::").next().unwrap_or(&tn).to_string();
        let fields: Vec<(usize, String, Ty)> = td
            .fields
            .iter()
            .enumerate()
            .map(|(i, fd)| (i, fd.name.clone(), fd.ty))
            .collect();
        let mut kinds = Vec::new();
        for (i, name, ty) in &fields {
            let opts = self.field_opts.get(&(t, *i)).cloned().unwrap_or_default();
            match self.kind_of(*ty, f, self.prog.ty(t).drop) {
                Ok(k) => kinds.push((name.clone(), *ty, k, opts)),
                Err(what) => {
                    self.err(
                        Diagnostic::new(
                            &E0418,
                            format!("`@[Derive({derive})]` can't convert `@{name}`: {what} isn't supported"),
                        )
                        .at(span)
                        .help("supported: strings, numbers, booleans, Time, enums without data, arrays, hashes with String keys, tuples, nilable types, and structs that derive it too"),
                    );
                    return;
                }
            }
        }
        for (name, _, k, opts) in &kinds {
            if opts.ignore && opts.default.is_none() && !matches!(k, Kind::Nilable(..)) {
                self.err(
                    Diagnostic::new(
                        &E0418,
                        format!("`@{name}` is ignored by `{derive}` but has no default"),
                    )
                    .at(span)
                    .help("give it a default, or a nilable type"),
                );
                return;
            }
        }
        let from = self.prog.ty(t).drop;
        let text = source(&short, f, &kinds, |ty| self.source_ty_name(ty, from));
        let parsed = rain_syntax::parse_at(&text, span);
        if !parsed.errors.is_empty() {
            // A bug in the generator: say so where the derive is.
            let first = parsed.errors[0].message.clone();
            self.err(
                Diagnostic::new(
                    &E0418,
                    format!("`@[Derive({derive})]` generated invalid code: {first}"),
                )
                .at(span),
            );
            return;
        }
        // `rain query expand` shows the generated source itself.
        let before = self.prog.derived.len();
        for item in parsed.file.items {
            let rain_syntax::ast::ExprKind::Def(def) = item.kind else {
                continue;
            };
            let def = *def;
            let mut params = Vec::new();
            for p in &def.params {
                let ty = match &p.ty {
                    Some(t) => self.resolve_ty(t, scope),
                    None => Ty::Error,
                };
                params.push(ParamDef {
                    name: p.name.text.clone(),
                    ty,
                    mode: p.mode,
                    default: None,
                });
            }
            let ret = match &def.ret {
                Some(r) => self.resolve_ty(r, scope),
                None => self.prog.prim(Prim::Nil),
            };
            self.add_derived(t, def, params, ret, scope, span);
        }
        self.prog.derived.truncate(before);
        self.prog.derived.push((t, text));
    }

    /// How a field of type `ty` is converted, or what isn't supported.
    fn kind_of(&mut self, ty: Ty, f: Format, from: usize) -> Result<Kind, String> {
        let name = self.source_ty_name(ty, from);
        let nil = self.prog.prim(Prim::Nil);
        if self.prog.is_union(ty) && self.prog.enum_of(ty).is_none() {
            let members = self.prog.union_members(ty);
            let others: Vec<Ty> = members.iter().copied().filter(|m| *m != nil).collect();
            if members.len() == 2 && others.len() == 1 {
                let inner = self.kind_of(others[0], f, from)?;
                return Ok(Kind::Nilable(
                    Box::new(inner),
                    self.source_ty_name(others[0], from),
                ));
            }
            return Err(format!("the union {name}"));
        }
        if let Some(p) = self.prog.prim_of(ty) {
            return match p {
                Prim::String => Ok(Kind::Str),
                Prim::Bool => Ok(Kind::Bool),
                Prim::Float64 => Ok(Kind::Float(false)),
                Prim::Float32 => Ok(Kind::Float(true)),
                Prim::Int8
                | Prim::Int16
                | Prim::Int32
                | Prim::Int64
                | Prim::UInt8
                | Prim::UInt16
                | Prim::UInt32
                | Prim::UInt64 => Ok(Kind::Int(p.name().to_string())),
                _ => Err(name),
            };
        }
        if let Some((t, args)) = self.prog.head(ty)
            && self.prog.ty(t).kind == TypeKind::Primitive(Prim::Array)
        {
            let inner = self.kind_of(args[0], f, from)?;
            return Ok(Kind::Array(
                Box::new(inner),
                self.source_ty_name(args[0], from),
            ));
        }
        if let Some((t, args)) = self.prog.head(ty)
            && is_tuple(&self.prog.ty(t).name)
        {
            let mut items = Vec::new();
            for a in args.clone() {
                let k = self.kind_of(a, f, from)?;
                if matches!(k, Kind::Nilable(..)) {
                    // Writing one would need its getter narrowed, which a
                    // `case` on a call can't do yet.
                    return Err(format!("{name} (a tuple with a nilable value)"));
                }
                items.push(k);
            }
            return Ok(Kind::Tuple(items));
        }
        if let Some((t, args)) = self.prog.head(ty)
            && self.prog.ty(t).name == "Hash"
            && args.len() == 2
        {
            if self.prog.prim_of(args[0]) != Some(Prim::String) {
                return Err(format!("{name} (keys must be String)"));
            }
            let inner = self.kind_of(args[1], f, from)?;
            return Ok(Kind::Hash(
                Box::new(inner),
                self.source_ty_name(args[1], from),
            ));
        }
        if name == format!("{}::Any", f.ns()) {
            return Ok(Kind::Any);
        }
        if name == "Time" {
            return Ok(Kind::Time);
        }
        if let Some(e) = self.prog.enum_of(ty) {
            let vs = self.prog.ty(e).variants.clone();
            if vs.iter().any(|v| !self.prog.ty(*v).fields.is_empty()) {
                return Err(format!("the enum {name}, whose members carry data,"));
            }
            let members = vs
                .iter()
                .map(|v| {
                    let n = &self.prog.ty(*v).name;
                    n.rsplit("::").next().unwrap_or(n).to_string()
                })
                .collect();
            return Ok(Kind::Enum(name, members));
        }
        if let Ty::Named(t) = ty
            && self.prog.ty(t).kind == TypeKind::Struct
        {
            let derived = self.serial_derives.contains(&(t, f.ns().to_string()));
            return Ok(Kind::Struct(name, derived));
        }
        Err(name)
    }
}

/// The generated methods as Rain source.
fn source(
    short: &str,
    f: Format,
    fields: &[(String, Ty, Kind, crate::collect::FieldOpts)],
    _name_of: impl Fn(Ty) -> String,
) -> String {
    let ns = f.ns();
    let w = f.word();
    let mut out = String::new();
    let mut n = 0usize;
    // Writing.
    let _ = writeln!(out, "def to_{w}(mut b : {ns}::Builder)");
    out.push_str("  b.start_object!\n");
    for (name, _, k, opts) in fields {
        if opts.ignore {
            continue;
        }
        let key = opts.key.clone().unwrap_or_else(|| name.clone());
        let keylit = lit(&key);
        match k {
            Kind::Nilable(inner, inner_name) => {
                // `case` narrows the field (`if x = @f` can't test a `Bool?`).
                let _ = writeln!(out, "  case @{name}\n  in Nil\n    nil\n  in {inner_name}");
                let _ = writeln!(out, "    b.field!({keylit})");
                write_value(&mut out, inner, &format!("@{name}"), w, 2, &mut n);
                out.push_str("  end\n");
            }
            _ => {
                let _ = writeln!(out, "  b.field!({keylit})");
                write_value(&mut out, k, &format!("@{name}"), w, 1, &mut n);
            }
        }
    }
    out.push_str("  b.end_object!\nend\n\n");
    let _ = writeln!(
        out,
        "def to_{w} : String\n  b = {ns}::Builder.new\n  to_{w}(mut b)\n  b.to_s\nend\n"
    );
    if f == Format::Json {
        let _ = writeln!(
            out,
            "def to_pretty_json : String\n  b = Json::Builder.new(indent: \"  \")\n  to_json(mut b)\n  b.to_s\nend\n"
        );
    }
    // Reading.
    let direct = if f == Format::Json {
        format!(
            "  r = Json::Reader.from(text)\n  v = {short}.from_json_reader(mut r)\n  return v if !v.nil? && r.done!\n"
        )
    } else {
        String::new()
    };
    let _ = writeln!(
        out,
        "def self.from_{w}(text : String) : {short} | {ns}::ParseError\n{direct}  any = try {ns}.parse(text)\n  {short}.from_{w}_any(any)\nend\n"
    );
    if f == Format::Json {
        read_direct(&mut out, short, fields, &_name_of, &mut n);
    }
    // Values are matched and lent where they are (see the module's doc).
    let obj = f.object();
    let _ = writeln!(
        out,
        "def self.from_{w}_any(any : {ns}::Any) : {short} | {ns}::ParseError"
    );
    let _ = writeln!(
        out,
        "  return {ns}.too_deep({}) if ::Os.stack_low\n  case any\n  in {ns}::Any::{obj}(h)\n    {short}.from_{w}_hash(h)\n  else\n    {ns}.not_object(any, {})\n  end\nend\n",
        lit(short),
        lit(short)
    );
    let _ = writeln!(
        out,
        "private def self.from_{w}_hash(h : Hash(String, {ns}::Any)) : {short} | {ns}::ParseError"
    );
    let mut args = Vec::new();
    for (i, (name, ty, k, opts)) in fields.iter().enumerate() {
        let key = opts.key.clone().unwrap_or_else(|| name.clone());
        let keylit = lit(&key);
        let local = format!("f{i}");
        let tn = _name_of(*ty);
        let read = format!("try {short}.{w}_field_{name}(h)");
        match (k, &opts.default, opts.ignore) {
            (_, Some(d), true) => {
                let _ = writeln!(out, "  {local} : {tn} = {d}");
            }
            (_, None, true) => {
                let _ = writeln!(out, "  {local} : {tn} = nil");
            }
            (_, Some(d), false) => {
                let _ = writeln!(out, "  {local} : {tn} = {d}");
                let _ = writeln!(out, "  {local} = {read} unless {ns}.absent?(h[{keylit}]?)");
                // An explicit `null` makes a nilable field nil; others keep
                // their default.
                if matches!(k, Kind::Nilable(..)) {
                    let _ = writeln!(out, "  {local} = nil if {ns}.null_at?(h, {keylit})");
                }
            }
            (Kind::Nilable(..), None, false) => {
                let _ = writeln!(out, "  {local} : {tn} = nil");
                let _ = writeln!(out, "  {local} = {read} unless {ns}.absent?(h[{keylit}]?)");
            }
            (_, None, false) => {
                let _ = writeln!(out, "  {local} = {read}");
            }
        }
        args.push(format!("{name}: {local}"));
    }
    let _ = writeln!(out, "  {short}.new({})\nend\n", args.join(", "));
    // One reader per field: its value from a present `Any`, and the
    // field's value from the object or a "missing" error.
    for (name, ty, k, opts) in fields {
        let key = opts.key.clone().unwrap_or_else(|| name.clone());
        let (inner, inner_name) = match k {
            Kind::Nilable(i, iname) => (i.as_ref().clone(), iname.clone()),
            other => (other.clone(), _name_of(*ty)),
        };
        if !opts.ignore {
            let keylit = lit(&key);
            let _ = writeln!(
                out,
                "private def self.{w}_field_{name}(h : Hash(String, {ns}::Any)) : {inner_name} | {ns}::ParseError\n  if v = h[{keylit}]?\n    return {short}.{w}_read_{name}(v) unless v.null?\n  end\n  {ns}.missing({keylit})\nend\n"
            );
        }
        let _ = writeln!(
            out,
            "private def self.{w}_read_{name}(v : {ns}::Any) : {inner_name} | {ns}::ParseError"
        );
        let mut stmts = String::new();
        let value = read_value(&mut stmts, &inner, "v", &key, f, 1, &mut n);
        out.push_str(&stmts);
        let _ = writeln!(out, "  {value}\nend\n");
    }
    out
}

/// Whether a type's name is one of the tuple structs, `Tuple2` to `Tuple8`.
fn is_tuple(name: &str) -> bool {
    let short = name.rsplit("::").next().unwrap_or(name);
    short
        .strip_prefix("Tuple")
        .and_then(|d| d.parse::<usize>().ok())
        .is_some_and(|n| (2..=8).contains(&n))
}

/// A Rain string literal.
fn lit(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '#' => out.push_str("\\#"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn pad(depth: usize) -> String {
    "  ".repeat(depth)
}

/// Statements that write `val` (a place) to the builder `b`.
fn write_value(out: &mut String, k: &Kind, val: &str, w: &str, depth: usize, n: &mut usize) {
    let p = pad(depth);
    match k {
        Kind::Str => {
            let _ = writeln!(out, "{p}b.string!({val})");
        }
        Kind::Int(t) if t == "Int64" => {
            let _ = writeln!(out, "{p}b.int!({val})");
        }
        Kind::Int(_) => {
            let _ = writeln!(out, "{p}b.int!({val}.to_i64)");
        }
        Kind::Float(false) => {
            let _ = writeln!(out, "{p}b.float!({val})");
        }
        Kind::Float(true) => {
            let _ = writeln!(out, "{p}b.float!({val}.to_f64)");
        }
        Kind::Bool => {
            let _ = writeln!(out, "{p}b.bool!({val})");
        }
        Kind::Any | Kind::Struct(..) => {
            let _ = writeln!(out, "{p}{val}.to_{w}(mut b)");
        }
        Kind::Time => {
            let _ = writeln!(out, "{p}b.time!({val})");
        }
        Kind::Enum(..) => {
            let _ = writeln!(out, "{p}b.string!({val}.to_s.underscore)");
        }
        Kind::Array(inner, _) => {
            *n += 1;
            let x = format!("x{n}");
            let _ = writeln!(out, "{p}b.start_array!");
            let _ = writeln!(out, "{p}{val}.each do |{x}|");
            write_value(out, inner, &x, w, depth + 1, n);
            let _ = writeln!(out, "{p}end");
            let _ = writeln!(out, "{p}b.end_array!");
        }
        Kind::Hash(inner, _) => {
            *n += 1;
            let (kv, vv) = (format!("k{n}"), format!("v{n}"));
            let _ = writeln!(out, "{p}b.start_object!");
            let _ = writeln!(out, "{p}{val}.each do |{kv}, {vv}|");
            let _ = writeln!(out, "{p}  b.field!({kv})");
            write_value(out, inner, &vv, w, depth + 1, n);
            let _ = writeln!(out, "{p}end");
            let _ = writeln!(out, "{p}b.end_object!");
        }
        Kind::Tuple(items) => {
            let _ = writeln!(out, "{p}b.start_array!");
            for (i, item) in items.iter().enumerate() {
                write_value(out, item, &format!("{val}.item{i}"), w, depth, n);
            }
            let _ = writeln!(out, "{p}b.end_array!");
        }
        Kind::Nilable(inner, inner_name) => {
            let _ = writeln!(
                out,
                "{p}case {val}\n{p}in Nil\n{p}  b.null!\n{p}in {inner_name}"
            );
            write_value(out, inner, val, w, depth + 1, n);
            let _ = writeln!(out, "{p}end");
        }
    }
}

/// Statements that read `var` (a present `Any`) as `k`, and the expression
/// for the value; errors name `key`.
#[allow(clippy::too_many_arguments)]
fn read_value(
    out: &mut String,
    k: &Kind,
    var: &str,
    key: &str,
    f: Format,
    depth: usize,
    n: &mut usize,
) -> String {
    let (ns, w, obj) = (f.ns(), f.word(), f.object());
    let p = pad(depth);
    let key_l = lit(key);
    match k {
        Kind::Str => format!("(try {ns}.read_string({var}, {key_l}))"),
        Kind::Int(t) if t == "Int64" => format!("(try {ns}.read_int({var}, {key_l}))"),
        Kind::Int(t) if t == "Int32" => format!("(try {ns}.read_int32({var}, {key_l}))"),
        Kind::Int(t) => {
            let (conv, min, max) = match t.as_str() {
                "Int8" => ("to_i8", "-128", "127"),
                "Int16" => ("to_i16", "-32768", "32767"),
                "UInt8" => ("to_u8", "0", "255"),
                "UInt16" => ("to_u16", "0", "65535"),
                "UInt32" => ("to_u32", "0", "4294967295"),
                _ => ("to_u64", "0", "9223372036854775807"),
            };
            format!("(try {ns}.read_int_in({var}, {key_l}, {min}, {max})).{conv}")
        }
        Kind::Float(false) => format!("(try {ns}.read_float({var}, {key_l}))"),
        Kind::Float(true) => format!("(try {ns}.read_float32({var}, {key_l}))"),
        Kind::Bool => format!("(try {ns}.read_bool({var}, {key_l}))"),
        Kind::Any => format!("{var}.clone"),
        Kind::Time => format!("(try {ns}.read_time({var}, {key_l}))"),
        Kind::Struct(name, _) => format!("(try {name}.from_{w}_any({var}))"),
        Kind::Enum(name, members) => {
            *n += 1;
            let (s, e) = (format!("s{n}"), format!("e{n}"));
            let _ = writeln!(out, "{p}{s} = try {ns}.read_string({var}, {key_l})");
            let _ = writeln!(out, "{p}{e} = case {ns}.enum_word({s})");
            for m in members {
                let _ = writeln!(out, "{p}  when {} then {name}::{m}", lit(&m.to_lowercase()));
            }
            let _ = writeln!(out, "{p}  else return {ns}.unknown_enum(\"{name}\", {s})");
            let _ = writeln!(out, "{p}end");
            e
        }
        Kind::Array(inner, iname) => {
            *n += 1;
            let (a, o, x) = (format!("a{n}"), format!("o{n}"), format!("x{n}"));
            let _ = writeln!(out, "{p}{o} = [] of {iname}");
            let _ = writeln!(out, "{p}case {var}\n{p}in {ns}::Any::Array({a})");
            let _ = writeln!(out, "{p}  {a}.each do |{x}|");
            let v = read_value(out, inner, &x, &format!("{key}[]"), f, depth + 2, n);
            let _ = writeln!(out, "{p}    {o} << {v}");
            let _ = writeln!(out, "{p}  end");
            let _ = writeln!(
                out,
                "{p}else\n{p}  return {ns}.not_array({var}, {key_l})\n{p}end"
            );
            o
        }
        Kind::Hash(inner, iname) => {
            *n += 1;
            let (h, o, kv, vv) = (
                format!("h{n}"),
                format!("o{n}"),
                format!("k{n}"),
                format!("v{n}"),
            );
            let _ = writeln!(out, "{p}{o} = {{}} of String => {iname}");
            let _ = writeln!(out, "{p}case {var}\n{p}in {ns}::Any::{obj}({h})");
            let _ = writeln!(out, "{p}  {h}.each do |{kv}, {vv}|");
            let v = read_value(out, inner, &vv, &format!("{key}{{}}"), f, depth + 2, n);
            let _ = writeln!(out, "{p}    {o}[{kv}.clone] = {v}");
            let _ = writeln!(out, "{p}  end");
            let _ = writeln!(
                out,
                "{p}else\n{p}  return {ns}.not_object({var}, {key_l})\n{p}end"
            );
            o
        }
        Kind::Tuple(items) => {
            *n += 1;
            let (a, t) = (format!("a{n}"), format!("t{n}"));
            let count = items.len();
            let _ = writeln!(out, "{p}{t} = case {var}\n{p}in {ns}::Any::Array({a})");
            let _ = writeln!(
                out,
                "{p}  return {ns}::ParseError.about(\"Expected {count} values in \" + {key_l} + \", found #{{{a}.size}}\") unless {a}.size == {count}"
            );
            let mut values = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let v = read_value(
                    out,
                    item,
                    &format!("{a}[{i}]"),
                    &format!("{key}[{i}]"),
                    f,
                    depth + 1,
                    n,
                );
                values.push(v);
            }
            let _ = writeln!(out, "{p}  {{{}}}", values.join(", "));
            let _ = writeln!(
                out,
                "{p}else\n{p}  return {ns}.not_array({var}, {key_l})\n{p}end"
            );
            t
        }
        Kind::Nilable(inner, iname) => {
            *n += 1;
            let r = format!("r{n}");
            let _ = writeln!(out, "{p}{r} : {iname}? = nil");
            let _ = writeln!(out, "{p}unless {var}.null?");
            let v = read_value(out, inner, var, key, f, depth + 1, n);
            let _ = writeln!(out, "{p}  {r} = {v}");
            let _ = writeln!(out, "{p}end");
            r
        }
    }
}

/// `self.from_json_reader`: the fields straight from the text, or nil and a
/// stopped reader (see the module's doc).
///
/// It leaves from as few places as it can: each `return` ends the life of
/// every field, so one per field made compiling grow with the square of
/// their number. What it can't take stops the reader instead, whose reads
/// then give empty values and end the loops.
fn read_direct(
    out: &mut String,
    short: &str,
    fields: &[(String, Ty, Kind, crate::collect::FieldOpts)],
    name_of: &impl Fn(Ty) -> String,
    n: &mut usize,
) {
    let _ = writeln!(
        out,
        "def self.from_json_reader(mut r : Json::Reader) : {short}?\n  return nil unless r.start_object!"
    );
    let mut args = Vec::new();
    let mut needed = Vec::new();
    // Fields held as `T?` until the end, for want of a value to start with.
    let mut unwrapped = String::new();
    for (i, (name, ty, k, opts)) in fields.iter().enumerate() {
        let tn = name_of(*ty);
        if opts.default.is_none() && !matches!(k, Kind::Nilable(..)) {
            needed.push(format!("s{i}"));
        }
        let (tn, value) = match (k, &opts.default) {
            (_, Some(d)) => (tn, d.clone()),
            (Kind::Nilable(..), None) => (tn, "nil".into()),
            (_, None) => match empty(k) {
                Some(e) => (tn, e),
                None => {
                    let _ = writeln!(unwrapped, "  return nil if f{i}.nil?");
                    (format!("{tn}?"), "nil".into())
                }
            },
        };
        let _ = writeln!(out, "  f{i} : {tn} = {value}");
        if !opts.ignore {
            let _ = writeln!(out, "  s{i} = false");
        }
        args.push(format!("{name}: f{i}"));
    }
    out.push_str("  while r.next_key!\n");
    let mut word = "if";
    for (i, (name, _, k, opts)) in fields.iter().enumerate() {
        if opts.ignore {
            continue;
        }
        let key = opts.key.clone().unwrap_or_else(|| name.clone());
        let _ = writeln!(out, "    {word} r.key?({})", lit(&key));
        word = "elsif";
        let nilable = matches!(k, Kind::Nilable(..));
        let inner = match k {
            Kind::Nilable(inner, _) => inner,
            other => other,
        };
        // A `null` is a missing key; an explicit one makes a nilable field
        // nil whatever its default.
        let (mut p, mut depth) = ("      ", 3);
        let optional = nilable || opts.default.is_some();
        if optional {
            let _ = writeln!(out, "      if r.value!(s{i})");
            (p, depth) = ("        ", 4);
        } else {
            let _ = writeln!(out, "      r.need!(s{i})");
        }
        let (v, maybe) = direct_value(out, inner, depth, n);
        // Only a field with a default and no room for nil needs a test.
        let (v, test) = if maybe && optional && !nilable {
            let v = held(out, v, true, depth, n);
            let test = format!(" unless {v}.nil?");
            (v, test)
        } else {
            (v, String::new())
        };
        let _ = writeln!(out, "{p}f{i} = {v}{test}");
        if nilable {
            let _ = writeln!(out, "      else\n        f{i} = nil");
        }
        if optional {
            out.push_str("      end\n");
        }
        let _ = writeln!(out, "      s{i} = true");
    }
    if word == "if" {
        out.push_str("    r.skip!\n");
    } else {
        out.push_str("    else\n      r.skip!\n    end\n");
    }
    out.push_str("  end\n");
    if !needed.is_empty() {
        let _ = writeln!(out, "  r.stop_if!(!({}))", needed.join(" && "));
    }
    let _ = writeln!(
        out,
        "  return nil if r.failed?\n{unwrapped}  {short}.new({})\nend\n",
        args.join(", ")
    );
}

/// A value to start a local of kind `k` with, if there's a cheap one.
fn empty(k: &Kind) -> Option<String> {
    Some(match k {
        Kind::Str => "\"\"".into(),
        Kind::Int(t) if t == "Int64" => "0_i64".into(),
        Kind::Int(t) => format!(
            "0_{}",
            t.to_lowercase().replace("uint", "u").replace("int", "i")
        ),
        Kind::Float(false) => "0.0".into(),
        Kind::Float(true) => "0.0_f32".into(),
        Kind::Bool => "false".into(),
        Kind::Array(_, t) => format!("[] of {t}"),
        Kind::Hash(_, t) => format!("{{}} of String => {t}"),
        _ => return None,
    })
}

/// Statements that read the next value from the reader `r` as `k`, and the
/// expression for it, with whether that may be nil: only when the reader
/// stopped.
fn direct_value(out: &mut String, k: &Kind, depth: usize, n: &mut usize) -> (String, bool) {
    let p = pad(depth);
    *n += 1;
    let v = format!("d{n}");
    let plain = match k {
        Kind::Str => "r.string!".into(),
        Kind::Int(t) => {
            let (conv, min, max) = match t.as_str() {
                "Int64" => return ("r.int!".into(), false),
                "Int8" => ("to_i8", "-128", "127"),
                "Int16" => ("to_i16", "-32768", "32767"),
                "Int32" => ("to_i32", "-2147483648", "2147483647"),
                "UInt8" => ("to_u8", "0", "255"),
                "UInt16" => ("to_u16", "0", "65535"),
                "UInt32" => ("to_u32", "0", "4294967295"),
                _ => ("to_u64", "0", "9223372036854775807"),
            };
            format!("r.int_in!({min}, {max}).{conv}")
        }
        Kind::Float(false) => "r.float!".into(),
        Kind::Float(true) => "r.float32!".into(),
        Kind::Bool => "r.bool!".into(),
        Kind::Any => "r.any!".into(),
        Kind::Time => return ("r.time!".into(), true),
        Kind::Struct(name, true) => {
            return (format!("{name}.from_json_reader(mut r)"), true);
        }
        Kind::Struct(name, false) => {
            let _ = writeln!(
                out,
                "{p}{v} : {name}? = nil\n{p}a{v} = r.any!\n{p}unless r.failed?\n{p}  b{v} = {name}.from_json_any(a{v})\n{p}  if b{v}.is_a?(Json::ParseError)\n{p}    r.stop_if!(true)\n{p}  else\n{p}    {v} = b{v}\n{p}  end\n{p}end"
            );
            return (v, true);
        }
        Kind::Enum(name, members) => {
            let _ = writeln!(out, "{p}{v} = case Json.enum_word(r.string!)");
            for m in members {
                let _ = writeln!(out, "{p}  when {} then {name}::{m}", lit(&m.to_lowercase()));
            }
            let first = members.first().map_or("", |m| m.as_str());
            let _ = writeln!(
                out,
                "{p}  else\n{p}    r.stop_if!(true)\n{p}    {name}::{first}\n{p}end"
            );
            v
        }
        Kind::Array(inner, iname) => {
            let _ = writeln!(
                out,
                "{p}{v} = [] of {iname}\n{p}_ = r.start_array!\n{p}while r.next_item!"
            );
            let (x, maybe) = direct_value(out, inner, depth + 1, n);
            let x = held(out, x, maybe, depth + 1, n);
            let test = if maybe {
                format!(" unless {x}.nil?")
            } else {
                String::new()
            };
            let _ = writeln!(out, "{p}  {v} << {x}{test}\n{p}end");
            v
        }
        Kind::Hash(inner, iname) => {
            let _ = writeln!(
                out,
                "{p}{v} = {{}} of String => {iname}\n{p}_ = r.start_object!\n{p}while r.next_key!\n{p}  k{v} = r.key"
            );
            let (x, maybe) = direct_value(out, inner, depth + 1, n);
            let x = held(out, x, maybe, depth + 1, n);
            let test = if maybe {
                format!(" unless {x}.nil?")
            } else {
                String::new()
            };
            let _ = writeln!(out, "{p}  {v}[k{v}] = {x}{test}\n{p}end");
            v
        }
        Kind::Tuple(items) => {
            let _ = writeln!(out, "{p}_ = r.start_array!");
            let mut values = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let _ = writeln!(out, "{p}r.stop_if!(!r.next_item!)");
                let (x, maybe) = direct_value(out, item, depth, n);
                let _ = writeln!(out, "{p}{v}_{i} = {x}");
                if maybe {
                    let _ = writeln!(out, "{p}return nil if {v}_{i}.nil?");
                }
                values.push(format!("{v}_{i}"));
            }
            let _ = writeln!(out, "{p}r.stop_if!(r.next_item!)");
            format!("{{{}}}", values.join(", "))
        }
        Kind::Nilable(inner, iname) => {
            let _ = writeln!(out, "{p}{v} : {iname}? = nil\n{p}unless r.null!");
            let (x, _) = direct_value(out, inner, depth + 1, n);
            let _ = writeln!(out, "{p}  {v} = {x}\n{p}end");
            v
        }
    };
    (plain, false)
}

/// `x` in a local of its own if it may be nil, so it can be tested and used.
fn held(out: &mut String, x: String, maybe: bool, depth: usize, n: &mut usize) -> String {
    if !maybe {
        return x;
    }
    *n += 1;
    let _ = writeln!(out, "{}e{n} = {x}", pad(depth));
    format!("e{n}")
}
