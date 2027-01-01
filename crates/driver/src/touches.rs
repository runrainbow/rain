//! What each function touches (SPEC §12, §16):
//! the
//! capabilities (`fs.read`, `fs.write`, `net`, `env`, `exec`, `ffi`) its
//! code uses directly or through anything it calls, transitively. Nothing
//! is written in signatures; `rain query signatures`, `rain doc --brief`
//! and `rain context` show it as a `# touches:` comment, and `rain query
//! touches NAME` shows the calls that lead to each.
//!
//! It's worked out per function key from what `rain check` already knows,
//! the same facts however much its cache left out, so the answer is the
//! same from a cold cache or a warm one:
//!
//! - each function's own capabilities, as [`crate::caps`] infers them for
//!   E0901 (its code's, its procs' and spawned blocks', and the standard
//!   library code's it calls: [`check_cache::Saved::caps`]);
//! - what it names ([`crate::index::func_refs`], kept in each record): a
//!   function it names (calls, yields to, passes) adds what that touches,
//!   in any drop. A generic function is one function here: what it names
//!   covers every instance;
//! - dynamic dispatch: a method that overrides or implements another
//!   (`contract_parents`) adds what it touches to that one, so a call
//!   through an interface or a parent class touches the union of what
//!   could run.
//!
//! A proc's code counts for the function that writes it (as for E0901),
//! not for one that calls a proc it was given.

use crate::check_cache::{self, Saved};
use crate::drop::{Drop, Project};
use crate::manifest::Capability;
use rain_hir::{FuncBody, FuncId, Program};
use std::collections::{BTreeMap, BTreeSet};

/// Capabilities as bits, by their place in [`Capability::ALL`].
pub type Bits = u8;

/// The bit of one capability.
pub fn bit(c: Capability) -> Bits {
    1 << Capability::ALL.iter().position(|x| *x == c).unwrap_or(0)
}

/// The capabilities in `b`, in the spec's order.
pub fn caps_of(b: Bits) -> Vec<Capability> {
    Capability::ALL
        .into_iter()
        .filter(|c| b & bit(*c) != 0)
        .collect()
}

/// `fs.read, net`, or the empty string.
pub fn names(b: Bits) -> String {
    caps_of(b)
        .iter()
        .map(|c| c.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Bits from `rain.yml` names (unknown ones left out).
pub fn from_names(list: &str) -> Bits {
    list.split(',')
        .filter_map(|n| Capability::from_name(n.trim()))
        .fold(0, |b, c| b | bit(c))
}

/// How one function leads to another.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Edge {
    /// It names it (a call, mostly).
    Names,
    /// The other overrides or implements it: a call to it can run that.
    Dispatch,
}

/// What every function of a program touches.
pub struct Graph {
    /// Each function's key ([`Program::func_keys`]).
    pub keys: Vec<String>,
    /// Each function's own capabilities: its code's and the standard
    /// library's it calls.
    pub own: Vec<Bits>,
    /// What each leads to, sorted.
    pub next: Vec<Vec<(u32, Edge)>>,
    /// What each touches.
    pub touches: Vec<Bits>,
    /// What the program's own (not standard) code reachable from each
    /// uses.
    pub user: Vec<Bits>,
    /// Whether each is the standard library's (a standard drop's or the
    /// core library's).
    pub std: Vec<bool>,
    /// The main drop's files (paths relative to its folder) whose code
    /// each function's answer depends on: its own, and those of what it
    /// leads to. Indexes into [`Graph::files`], sorted.
    pub reach: Vec<Vec<u32>>,
    /// The main drop's files, by path relative to its folder.
    pub files: Vec<String>,
    /// Each of those files' place in [`Graph::files`].
    file_index: BTreeMap<rain_diagnostics::FileId, u32>,
}

impl Graph {
    /// The rows the definition index keeps ([`crate::index`], table
    /// `touches`): each function that touches something, or whose answer
    /// depends on a file of the main drop other than its own. A function
    /// left out touches nothing and depends only on its own file (the
    /// main drop's) or none.
    pub fn rows(&self, program: &Program, main_drop: Option<usize>) -> BTreeMap<String, Row> {
        let mut acc: BTreeMap<&str, (Bits, BTreeSet<u32>)> = BTreeMap::new();
        for (i, k) in self.keys.iter().enumerate() {
            let own_file = self.own_file(program, main_drop, i);
            let mut others = self.reach[i]
                .iter()
                .copied()
                .filter(|f| Some(*f) != own_file)
                .peekable();
            if self.touches[i] == 0 && others.peek().is_none() {
                continue;
            }
            let e = acc.entry(k.as_str()).or_default();
            e.0 |= self.touches[i];
            e.1.extend(others);
        }
        acc.into_iter()
            .map(|(k, (caps, fs))| {
                let mut names: Vec<&str> = fs
                    .iter()
                    .map(|f| self.files[*f as usize].as_str())
                    .collect();
                names.sort_unstable();
                (
                    k.to_string(),
                    Row {
                        caps,
                        files: names.join("\n"),
                    },
                )
            })
            .collect()
    }

    /// The main drop's file function `i` is written in, if it's one.
    fn own_file(&self, program: &Program, main_drop: Option<usize>, i: usize) -> Option<u32> {
        let f = program.func(FuncId(i as u32));
        if Some(f.drop) != main_drop {
            return None;
        }
        self.file_index.get(&f.file).copied()
    }
}

/// A row of the index's `touches` table.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Row {
    /// What it touches.
    pub caps: Bits,
    /// The main drop's files, other than its own, its answer depends on:
    /// their paths, sorted, a line each.
    pub files: String,
}

/// Works out what every function of `program` touches, from what this
/// check saved.
pub fn compute(project: &Project, program: &Program, saved: &Saved) -> Graph {
    let keys = program.func_keys();
    let n = program.funcs.len();
    let mut by_key: std::collections::HashMap<&str, Vec<u32>> =
        std::collections::HashMap::with_capacity(n);
    for (i, k) in keys.iter().enumerate() {
        by_key.entry(k.as_str()).or_default().push(i as u32);
    }
    // The project's drops by the program's drop index (the core library
    // is among them).
    let drops: Vec<Option<&Drop>> = program
        .drops
        .iter()
        .map(|name| {
            project
                .drops
                .iter()
                .chain(project.core.iter())
                .find(|d| &d.name == name)
        })
        .collect();
    let main = project.drops.first();
    let main_drop = main.and_then(|m| program.drops.iter().position(|n| *n == m.name));
    // The main drop's files.
    let mut files: Vec<String> = Vec::new();
    let mut file_index: BTreeMap<rain_diagnostics::FileId, u32> = BTreeMap::new();
    if let Some(m) = main {
        let mut list: Vec<(String, rain_diagnostics::FileId)> = m
            .files
            .iter()
            .map(|f| (crate::index::rel(&f.path, m.root.as_deref()), f.id))
            .collect();
        list.sort();
        for (path, id) in list {
            file_index.insert(id, files.len() as u32);
            files.push(path);
        }
    }
    let mut own: Vec<Bits> = vec![0; n];
    let mut next: Vec<Vec<(u32, Edge)>> = vec![Vec::new(); n];
    for (i, f) in program.funcs.iter().enumerate() {
        let key = &keys[i];
        if let Some(c) = saved.caps.get(key) {
            own[i] = c.caps.iter().fold(0, |b, c| b | bit(*c));
        }
        let interface = drops
            .get(f.drop)
            .copied()
            .flatten()
            .and_then(|d| d.interface.as_ref());
        let refs: Option<check_cache::Refs> = saved
            .records
            .get(key)
            .map(|r| r.refs.clone())
            .or_else(|| saved.refs_only.get(key).map(|(_, r)| r.clone()))
            .or_else(|| {
                interface
                    .and_then(|l| l.records.get(key))
                    .map(|r| r.refs.clone())
            });
        let refs: Vec<std::rc::Rc<str>> = match refs {
            Some(r) => r.iter().cloned().collect(),
            None if matches!(f.body, FuncBody::Code(_)) => {
                crate::index::func_refs(program, &keys, FuncId(i as u32))
                    .into_iter()
                    .map(std::rc::Rc::from)
                    .collect()
            }
            None => Vec::new(),
        };
        for r in &refs {
            if let Some(k) = r.strip_prefix("f:") {
                for &g in by_key.get(k).into_iter().flatten() {
                    if g as usize != i {
                        next[i].push((g, Edge::Names));
                    }
                }
            }
        }
    }
    // A call to a method can run the methods that override or implement it.
    for (child, parents) in &program.contract_parents {
        for p in parents {
            if p != child {
                next[p.0 as usize].push((child.0, Edge::Dispatch));
            }
        }
    }
    for v in &mut next {
        v.sort_unstable();
        v.dedup_by_key(|(g, _)| *g);
    }
    // Each function's own file, then the strongly connected components,
    // each finished after everything it leads to (Tarjan's order).
    // The standard library and the core library: their own capabilities
    // already count the standard code they call, as lowered for the types
    // used (a `File`'s `print` calls `File#write`, not every `Io`'s), so
    // what they lead to inside the standard library adds nothing more;
    // only the program's own code they reach (a method of the program's
    // type that a generic or an interface call can run) does.
    let std_drop: Vec<bool> = drops
        .iter()
        .map(|d| d.is_none_or(|d| d.std || project.core.as_ref().is_some_and(|c| c.name == d.name)))
        .collect();
    let is_std = |i: usize| {
        std_drop
            .get(program.func(FuncId(i as u32)).drop)
            .copied()
            .unwrap_or(true)
    };
    // `user`: what the program's own (not standard) code reachable from a
    // function uses; `touches`: its own, that, and for the program's own
    // code what everything it leads to touches.
    let std: Vec<bool> = (0..n).map(is_std).collect();
    let mut user: Vec<Bits> = vec![0; n];
    let mut touches: Vec<Bits> = vec![0; n];
    // The main drop's files each reaches, as bits (`words` per function).
    let words = files.len().div_ceil(64).max(1);
    let mut reach: Vec<u64> = vec![0; n * words];
    for i in 0..n {
        let f = program.func(FuncId(i as u32));
        if Some(f.drop) == main_drop
            && let Some(x) = file_index.get(&f.file)
        {
            reach[i * words + (*x as usize) / 64] |= 1 << (x % 64);
        }
    }
    let mut comp_of: Vec<u32> = vec![u32::MAX; n];
    let mut fs: Vec<u64> = vec![0; words];
    for (ci, comp) in components(&next).into_iter().enumerate() {
        let ci = ci as u32;
        for &i in &comp {
            comp_of[i as usize] = ci;
        }
        let mut u: Bits = 0;
        fs.iter_mut().for_each(|w| *w = 0);
        for &i in &comp {
            let i = i as usize;
            if !std[i] {
                u |= own[i];
            }
            for w in 0..words {
                fs[w] |= reach[i * words + w];
            }
            for (g, _) in &next[i] {
                let g = *g as usize;
                if comp_of[g] != ci {
                    u |= user[g];
                    for w in 0..words {
                        fs[w] |= reach[g * words + w];
                    }
                }
            }
        }
        // The program's own functions here reach each other.
        let mut mine: Bits = u;
        for &i in &comp {
            let i = i as usize;
            if std[i] {
                continue;
            }
            mine |= own[i];
            for (g, _) in &next[i] {
                let g = *g as usize;
                mine |= if comp_of[g] == ci { own[g] } else { touches[g] };
            }
        }
        for &i in &comp {
            let i = i as usize;
            user[i] = u;
            touches[i] = if std[i] { own[i] | u } else { mine };
            reach[i * words..(i + 1) * words].copy_from_slice(&fs);
        }
    }
    let reach: Vec<Vec<u32>> = (0..n)
        .map(|i| {
            let mut out = Vec::new();
            for w in 0..words {
                let mut bits = reach[i * words + w];
                while bits != 0 {
                    let b = bits.trailing_zeros();
                    out.push((w * 64) as u32 + b);
                    bits &= bits - 1;
                }
            }
            out
        })
        .collect();
    Graph {
        keys,
        own,
        next,
        touches,
        user,
        std,
        reach,
        files,
        file_index,
    }
}

/// The strongly connected components of the graph `next`, each after
/// every component it leads to (Tarjan's algorithm, without recursion).
fn components(next: &[Vec<(u32, Edge)>]) -> Vec<Vec<u32>> {
    let n = next.len();
    const NONE: u32 = u32::MAX;
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut out: Vec<Vec<u32>> = Vec::new();
    let mut counter = 0u32;
    for root in 0..n {
        if index[root] != NONE {
            continue;
        }
        // (node, position in its list of what it leads to)
        let mut work: Vec<(u32, usize)> = vec![(root as u32, 0)];
        index[root] = counter;
        low[root] = counter;
        counter += 1;
        stack.push(root as u32);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut pos)) = work.last_mut() {
            let vu = v as usize;
            if let Some(&(w, _)) = next[vu].get(*pos) {
                *pos += 1;
                let wu = w as usize;
                if index[wu] == NONE {
                    index[wu] = counter;
                    low[wu] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[wu] = true;
                    work.push((w, 0));
                } else if on_stack[wu] {
                    low[vu] = low[vu].min(index[wu]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                let pu = parent as usize;
                low[pu] = low[pu].min(low[vu]);
            }
            if low[vu] == index[vu] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w as usize] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                comp.sort_unstable();
                out.push(comp);
            }
        }
    }
    out
}

/// One line of a chain `rain query touches` prints: a call (or the use
/// itself) at a place in the source.
struct Step {
    /// `src/weather.rn:31:5` (another drop's files start with its name;
    /// the standard library's with `std/`).
    at: String,
    file: String,
    line: u32,
    col: u32,
    /// The code there, on one line.
    code: String,
    /// What it reaches: `call` (a function of the program), `dispatch` (a
    /// method an interface or parent class call can run), `std` (the
    /// standard library, where the chain ends) or `use` (the code uses the
    /// capability itself: a C function, a raw pointer, an `Os` call).
    via: &'static str,
    /// What it calls or uses, as people write it.
    callee: String,
    /// For `std`: where in the standard library (`std/http`).
    library: Option<String>,
}

/// Where `span` is, for people: relative to the main drop's folder, with
/// another drop's name first, or `std/...` for the standard library.
fn place(project: &Project, span: rain_diagnostics::Span) -> (String, u32, u32) {
    let f = project.map.file(span.file);
    let lc = f.line_col(span.start);
    let mut file = f.name.clone();
    for (i, d) in project.drops.iter().chain(project.core.iter()).enumerate() {
        if let Some(df) = d.files.iter().find(|x| x.id == span.file) {
            if !d.std && project.core.as_ref().is_none_or(|c| c.name != d.name) {
                let rel = crate::index::rel(&df.path, d.root.as_deref());
                file = if i == 0 {
                    rel
                } else {
                    format!("{}:{rel}", d.name)
                };
            }
            break;
        }
    }
    (file, lc.line, lc.col)
}

/// The part of the standard library a file is in: `std/http`, `std/os`.
fn library(name: &str) -> String {
    let parts: Vec<&str> = name.split('/').collect();
    if parts.len() >= 2 && parts[0] == "std" {
        format!("std/{}", parts[1])
    } else {
        name.to_string()
    }
}

/// The source at `span`, on one line and at most 60 characters.
fn code_at(project: &Project, span: rain_diagnostics::Span) -> String {
    let text = &project.map.file(span.file).text;
    let s = text
        .get(span.start as usize..span.end as usize)
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(59).collect::<String>())
    } else {
        s
    }
}

/// Every call in function `f`'s checked body: where, and what it calls.
fn calls_in(program: &Program, f: usize) -> Vec<(rain_diagnostics::Span, FuncId)> {
    fn walk(e: &rain_hir::Expr, out: &mut Vec<(rain_diagnostics::Span, FuncId)>) {
        if let rain_hir::ExprKind::Call { func, .. } = &e.kind {
            out.push((e.span, *func));
        }
        for c in e.children() {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    if let FuncBody::Code(body) = &program.func(FuncId(f as u32)).body {
        walk(&body.expr, &mut out);
    }
    out.sort_by_key(|(s, _)| (s.file, s.start, s.end));
    out
}

/// The functions on the way from `from` to code that uses `cap`, `from`
/// first, each with how it's reached (shortest first, then by function
/// order): the last one uses it itself, or is the standard library's.
fn path_to(g: &Graph, from: usize, cap: Bits) -> Vec<(usize, Edge)> {
    let mut parent: BTreeMap<usize, (usize, Edge)> = BTreeMap::new();
    let mut seen: BTreeSet<usize> = BTreeSet::from([from]);
    let mut queue = std::collections::VecDeque::from([from]);
    let mut end = None;
    while let Some(v) = queue.pop_front() {
        let from_ours = v == from || parent.get(&v).is_some_and(|(p, _)| !g.std[*p]);
        if g.own[v] & cap != 0 && from_ours {
            end = Some(v);
            break;
        }
        for &(w, e) in &g.next[v] {
            let w = w as usize;
            // From the standard library, only to the program's code it can
            // run: its own uses are already in its own capabilities.
            let leads = if g.std[v] {
                g.user[w] & cap != 0
            } else {
                g.touches[w] & cap != 0
            };
            if leads && seen.insert(w) {
                parent.insert(w, (v, e));
                queue.push_back(w);
            }
        }
    }
    let Some(mut v) = end else {
        return vec![(from, Edge::Names)];
    };
    let mut out = vec![];
    while let Some(&(p, e)) = parent.get(&v) {
        out.push((v, e));
        v = p;
    }
    out.push((from, Edge::Names));
    out.reverse();
    out
}

/// The lines of one chain: from `path`'s first function down to the code
/// that uses `cap`.
fn steps(
    project: &Project,
    program: &Program,
    g: &Graph,
    saved: &check_cache::Saved,
    path: &[(usize, Edge)],
    cap: Capability,
) -> Vec<Step> {
    let mut out = Vec::new();
    let step = |span: rain_diagnostics::Span,
                via: &'static str,
                callee: String,
                library: Option<String>| {
        let (file, line, col) = place(project, span);
        Step {
            at: format!("{file}:{line}:{col}"),
            file,
            line,
            col,
            code: code_at(project, span),
            via,
            callee,
            library,
        }
    };
    for w in path.windows(2) {
        let ((v, _), (next, edge)) = (w[0], w[1]);
        let name = crate::query::name_of(program, FuncId(next as u32));
        let next_f = program.func(FuncId(next as u32));
        if edge == Edge::Dispatch {
            let mut s = step(next_f.span, "dispatch", name, None);
            s.code = crate::doc::signature(program, next_f, None);
            out.push(s);
            continue;
        }
        let call = calls_in(program, v)
            .into_iter()
            .find(|(_, f)| f.0 as usize == next);
        let lib = g.std[next].then(|| library(&project.map.file(next_f.span.file).name));
        let via = if g.std[next] { "std" } else { "call" };
        match call {
            Some((span, _)) => out.push(step(span, via, name, lib)),
            // Named without a call (passed as a value): its definition.
            None => out.push(step(next_f.span, via, name, lib)),
        }
        if g.std[next] {
            return out;
        }
    }
    // The last function uses it: its first use, as the check found it.
    let Some(&(last, _)) = path.last() else {
        return out;
    };
    let key = &g.keys[last];
    let use_ = saved
        .caps
        .get(key)
        .and_then(|c| c.uses.iter().find(|u| u.0 == cap).cloned());
    let def = program.def_spans.get(last).copied().flatten();
    if let (Some((_, a, b, callee)), Some(def)) = (use_, def) {
        let span = rain_diagnostics::Span::new(
            def.file,
            (def.start + a) as usize,
            (def.start + b) as usize,
        );
        // What's called there, if it's a function of the standard library.
        let called = calls_in(program, last)
            .into_iter()
            .filter(|(s, _)| s.file == span.file && s.start <= span.start && span.end <= s.end)
            .min_by_key(|(s, _)| s.end - s.start)
            .map(|(_, f)| f)
            .filter(|f| g.std[f.0 as usize]);
        match called {
            Some(f) => {
                let lib = library(&project.map.file(program.func(f).span.file).name);
                out.push(step(
                    span,
                    "std",
                    crate::query::name_of(program, f),
                    Some(lib),
                ));
            }
            None => out.push(step(span, "use", callee, None)),
        }
    }
    out
}

/// `rain query touches NAME`: what the function or method `name` touches,
/// and for each capability the calls that lead to the code using it.
pub fn query(path: &std::path::Path, name: &str, json_out: bool) -> Result<String, String> {
    // The bodies on the way from it are checked (not left out), so the
    // calls can be found in them: everything of the program's own drops
    // its records say it reaches.
    let wanted = name.to_string();
    let pick = move |p: &Program,
                     _: &BTreeMap<String, String>,
                     refs: &BTreeMap<String, (&str, &[std::rc::Rc<str>])>|
          -> BTreeSet<String> {
        let keys = p.func_keys();
        let ours = |f: FuncId| {
            let d = p.func(f).drop;
            Some(d) != p.core_drop && !crate::core::is_std_drop(&p.drops[d])
        };
        let mut by_key: BTreeMap<&str, Vec<FuncId>> = BTreeMap::new();
        for (i, k) in keys.iter().enumerate() {
            by_key.entry(k.as_str()).or_default().push(FuncId(i as u32));
        }
        let mut children: BTreeMap<FuncId, Vec<FuncId>> = BTreeMap::new();
        for (c, ps) in &p.contract_parents {
            for q in ps {
                children.entry(*q).or_default().push(*c);
            }
        }
        let mut todo: Vec<FuncId> = match crate::query::resolve(p, &wanted) {
            crate::query::Target::Funcs(fs) => fs.into_iter().collect(),
            _ => Vec::new(),
        };
        let mut seen: BTreeSet<FuncId> = BTreeSet::new();
        let mut out = BTreeSet::new();
        while let Some(f) = todo.pop() {
            if !seen.insert(f) {
                continue;
            }
            let key = &keys[f.0 as usize];
            if ours(f) {
                out.insert(key.clone());
            }
            for r in refs.get(key).map(|(_, r)| *r).unwrap_or(&[]) {
                if let Some(k) = r.strip_prefix("f:") {
                    todo.extend(by_key.get(k).into_iter().flatten().copied());
                }
            }
            todo.extend(children.get(&f).into_iter().flatten().copied());
        }
        out
    };
    let c = crate::query::checked_with_touches(path, Some(std::rc::Rc::new(pick)))
        .map_err(|project| rain_diagnostics::render::human(&project.map, &project.diagnostics))?;
    let (project, program, g) = (&c.project, &c.program, &c.graph);
    let targets: Vec<FuncId> = match crate::query::resolve(program, name) {
        crate::query::Target::Funcs(fs) => fs.into_iter().collect(),
        _ => {
            return Err(format!(
                "`{name}` isn't a function or method: give `name`, `Type#method` or `Type.method`"
            ));
        }
    };
    if targets.is_empty() {
        return Err(format!("nothing is named `{name}`"));
    }
    let mut text = String::new();
    let mut funcs = Vec::new();
    for f in targets {
        let i = f.0 as usize;
        let shown = crate::query::name_of(program, f);
        let bits = g.touches[i];
        let (file, line, _) = place(project, program.func(f).span);
        let mut chains = Vec::new();
        for cap in caps_of(bits) {
            let path = path_to(g, i, bit(cap));
            chains.push((cap, steps(project, program, g, &c.saved, &path, cap)));
        }
        if !text.is_empty() {
            text.push('\n');
        }
        if bits == 0 {
            text.push_str(&format!("{shown} touches nothing\n"));
        } else {
            text.push_str(&format!("{shown} touches {}\n\n", names(bits)));
            let at_w = chains
                .iter()
                .flat_map(|(_, s)| s.iter().map(|x| x.at.len()))
                .max()
                .unwrap_or(0);
            let code_w = chains
                .iter()
                .flat_map(|(_, s)| s.iter().map(|x| x.code.chars().count()))
                .max()
                .unwrap_or(0);
            for (cap, ss) in &chains {
                if ss.is_empty() {
                    text.push_str(&format!("{:<10}(in the standard library)\n", cap.name()));
                }
                for (n, s) in ss.iter().enumerate() {
                    let lead = if n == 0 {
                        format!("{:<10}", cap.name())
                    } else {
                        " ".repeat(12)
                    };
                    let pad = if n == 0 { 2 } else { 0 };
                    let note = match (s.via, &s.library) {
                        ("std", Some(l)) => format!("({l})"),
                        ("dispatch", _) => format!("(could run {})", s.callee),
                        ("use", _) => format!("({})", s.callee),
                        _ => String::new(),
                    };
                    let code_pad = code_w.saturating_sub(s.code.chars().count());
                    let line = format!(
                        "{lead}{:<w$}  {}{}  {note}",
                        s.at,
                        s.code,
                        " ".repeat(code_pad),
                        w = at_w + pad
                    );
                    text.push_str(line.trim_end());
                    text.push('\n');
                }
            }
        }
        funcs.push(serde_json::json!({
            "key": g.keys[i],
            "name": shown,
            "file": file,
            "line": line,
            "touches": caps_of(bits).iter().map(|c| c.name()).collect::<Vec<_>>(),
            "chains": chains.iter().map(|(cap, ss)| serde_json::json!({
                "capability": cap.name(),
                "steps": ss.iter().map(|s| serde_json::json!({
                    "file": s.file,
                    "line": s.line,
                    "col": s.col,
                    "code": s.code,
                    "via": s.via,
                    "callee": s.callee,
                    "library": s.library,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }));
    }
    if json_out {
        Ok(format!(
            "{}\n",
            serde_json::json!({"version": 1, "name": name, "functions": funcs})
        ))
    } else {
        Ok(text)
    }
}

/// What the last clean check recorded about what functions touch, for
/// `rain context`, which checks only signatures and so can't work it out
/// (docs/context.md, "What functions touch").
pub struct Stored {
    /// The index's rows ([`Graph::rows`]).
    rows: BTreeMap<String, Row>,
    /// The drops of the program the last clean check checked.
    drops: BTreeSet<String>,
    /// The main drop's files (paths relative to its folder) that changed
    /// since, or are new.
    pub changed: BTreeSet<String>,
    /// Why nothing can be said, when nothing can: no clean check recorded
    /// it, or the compiler or a dependency changed since.
    pub unknown: Option<String>,
}

impl Stored {
    /// Nothing known, for no stated reason (until [`Stored::load`]).
    pub fn nothing() -> Stored {
        Stored {
            rows: BTreeMap::new(),
            drops: BTreeSet::new(),
            changed: BTreeSet::new(),
            unknown: Some(String::new()),
        }
    }

    /// Whether drop `name` was part of the program the last clean check
    /// checked.
    pub fn checked(&self, name: &str) -> bool {
        self.drops.contains(name)
    }

    /// What the index of `project` (as `rain context` loaded it) says, and
    /// whether it still holds.
    pub fn load(project: &Project) -> Stored {
        let none = |why: &str| Stored {
            rows: BTreeMap::new(),
            drops: BTreeSet::new(),
            changed: BTreeSet::new(),
            unknown: Some(why.to_string()),
        };
        let never = "no clean `rain check` of this drop has recorded it yet (run `rain check`)";
        if !crate::index::enabled() {
            return none("the definition index is off (RAIN_INDEX=0)");
        }
        let Some(db) = crate::index::db_of(project).and_then(|f| crate::index::open_read(&f))
        else {
            return none(never);
        };
        match crate::index::meta(&db, "touches") {
            None => return none(never),
            Some(c) if c != check_cache::compiler_id() => {
                return none(
                    "the compiler changed since the last clean `rain check` (run it again)",
                );
            }
            Some(_) => {}
        }
        // The other drops as they were then (not the standard ones: those
        // go with the compiler).
        let then: BTreeMap<String, String> = crate::index::meta(&db, "drops")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        for d in project.drops.iter().skip(1).filter(|d| !d.std && !d.tests) {
            let v = match (&d.interface, d.from_interface) {
                (Some(i), true) => i.header().source_hash.clone(),
                _ => crate::iface::source_hash(&project.map, d),
            };
            if then.get(&d.name) != Some(&v) {
                return none(&format!(
                    "drop `{}` changed since the last clean `rain check` (run it again)",
                    d.name
                ));
            }
        }
        // The drop's own files: changed since, or new.
        let mut changed = BTreeSet::new();
        if let Some(main) = project.drops.first() {
            let root = main.root.as_deref();
            let loaded: BTreeMap<String, String> = main
                .files
                .iter()
                .map(|f| {
                    (
                        crate::index::rel(&f.path, root),
                        crate::index::hash(&[&project.map.file(f.id).text]),
                    )
                })
                .collect();
            let recorded: BTreeMap<String, String> = crate::index::read_files(&db)
                .unwrap_or_default()
                .into_iter()
                .collect();
            for (path, h) in &recorded {
                let now = match loaded.get(path) {
                    Some(x) => Some(x.clone()),
                    None => {
                        let full =
                            root.map_or_else(|| std::path::PathBuf::from(path), |r| r.join(path));
                        std::fs::read_to_string(full)
                            .ok()
                            .map(|t| crate::index::hash(&[&t]))
                    }
                };
                if now.as_ref() != Some(h) {
                    changed.insert(path.clone());
                }
            }
            for path in loaded.keys() {
                if !recorded.contains_key(path) {
                    changed.insert(path.clone());
                }
            }
        }
        Stored {
            rows: crate::index::read_touches(&db).unwrap_or_default(),
            drops: crate::index::meta(&db, "touches_drops")
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect(),
            changed,
            unknown: None,
        }
    }

    /// What the function with `key` touches, if that's known: `own_file`
    /// is the file of the drop being described it's in, if it's one.
    pub fn of(&self, key: &str, own_file: Option<&str>) -> Option<Bits> {
        if self.unknown.is_some() || own_file.is_some_and(|f| self.changed.contains(f)) {
            return None;
        }
        match self.rows.get(key) {
            Some(r) if r.files.split('\n').any(|f| self.changed.contains(f)) => None,
            Some(r) => Some(r.caps),
            None => Some(0),
        }
    }
}
