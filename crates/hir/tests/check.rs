//! Checker tests that look at the produced program, not just diagnostics.

use rain_diagnostics::SourceMap;
use rain_hir::{Input, InputDrop, InputFile, Program, Ty, TypeKind, check};
use rain_syntax::ast;

const CORE: &[&str] = &[
    "core/core",
    "core/comparable",
    "core/int",
    "core/float",
    "core/bool",
    "core/char",
    "core/nil",
    "core/hash",
    "core/atomic",
    "core/pointer",
    "core/libc",
    "core/replace",
    "core/range",
    "core/iterator",
    "core/tuple",
    "alloc/string",
    "alloc/to_s",
    "alloc/array",
    "alloc/shared",
    "alloc/arena",
    "alloc/hash",
    "alloc/set",
    "alloc/error",
    "alloc/range",
    "alloc/iterator",
    "alloc/regex",
];

fn program(src: &str) -> (Program, Vec<String>) {
    let mut map = SourceMap::new();
    let mut core_asts: Vec<(rain_diagnostics::FileId, ast::File, Vec<usize>)> = Vec::new();
    for name in CORE {
        let path = format!("{}/../../std/{name}.rn", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let id = map.add(format!("std/{name}.rn"), text.clone());
        let parsed = rain_syntax::parse(id, &text);
        assert!(parsed.errors.is_empty(), "{name}: {:?}", parsed.errors);
        core_asts.push((id, parsed.file, Vec::new()));
    }
    // Every core file may see every other one.
    let all: Vec<usize> = (0..CORE.len()).collect();
    let id = map.add("main.rn", src);
    let parsed = rain_syntax::parse(id, src);
    assert!(
        parsed.errors.is_empty(),
        "{:?}",
        parsed.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
    );
    let input = Input {
        map: &map,
        drops: vec![
            InputDrop {
                name: "main".into(),
                namespace: "Main".into(),
                core: false,
                stripped: None,
                contracts_dev_only: false,
                files: vec![InputFile {
                    id,
                    ast: &parsed.file,
                    requires: vec![],
                    drop_requires: vec![],
                    templates: Vec::new(),
                    embeds: Vec::new(),
                }],
            },
            InputDrop {
                name: "core".into(),
                namespace: "Core".into(),
                core: true,
                stripped: None,
                contracts_dev_only: false,
                files: core_asts
                    .iter()
                    .map(|(id, f, _)| InputFile {
                        id: *id,
                        ast: f,
                        requires: all.clone(),
                        drop_requires: vec![],
                        templates: Vec::new(),
                        embeds: Vec::new(),
                    })
                    .collect(),
            },
        ],
        main_drop: Some(0),
        embeds: Vec::new(),
    };
    let (prog, diags) = check(&input);
    (
        prog,
        diags
            .into_iter()
            .map(|d| format!("{} {}", d.code.id, d.message))
            .collect(),
    )
}

fn ty_named<'p>(prog: &'p Program, name: &str) -> &'p rain_hir::TypeDef {
    prog.types
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no type {name}"))
}

#[test]
fn implicit_copy_for_primitive_only_structs() {
    let (prog, diags) = program(
        "struct Point\n  @x : Int64\n  @y : Int64\nend\n\nstruct Line\n  @a : Point\n  @b : Point\nend\n\nstruct Doc\n  @title : String\nend\n\nstruct Holder\n  @doc : Doc\n  @n : Int64\nend\n",
    );
    assert!(diags.is_empty(), "{diags:?}");
    assert!(ty_named(&prog, "Point").is_copy);
    assert!(
        ty_named(&prog, "Line").is_copy,
        "structs of copy structs copy too"
    );
    assert!(!ty_named(&prog, "Doc").is_copy, "String moves");
    assert!(!ty_named(&prog, "Holder").is_copy);
    assert!(ty_named(&prog, "Int64").is_copy);
    assert!(!ty_named(&prog, "String").is_copy);
}

#[test]
fn generated_members() {
    let (prog, diags) = program(
        "struct Account\n  getter owner : String\n  property nickname : String = \"\"\n  @balance : Int64 = 0\nend\n",
    );
    assert!(diags.is_empty(), "{diags:?}");
    let t = ty_named(&prog, "Account");
    assert_eq!(t.kind, TypeKind::Struct);
    let new = prog.func(t.class_methods["new"][0]);
    assert_eq!(
        new.params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["owner", "nickname", "balance"]
    );
    assert_eq!((new.min_args(), new.max_args()), (1, 3));
    assert!(
        t.methods.contains_key("owner")
            && t.methods.contains_key("nickname")
            && t.methods.contains_key("nickname=")
    );
    assert!(
        !t.methods.contains_key("balance"),
        "private fields get no accessor"
    );
}

#[test]
fn main_and_inferred_returns() {
    let (prog, diags) = program("private def twice(x : Int64) = x * 2\n\nputs twice(21)\n");
    assert!(diags.is_empty(), "{diags:?}");
    let main = prog.main.expect("entry statements become main");
    assert_eq!(prog.func(main).name, "main");
    let twice = prog.free_funcs[0]["twice"][0];
    assert_eq!(prog.ty_name(prog.func(twice).ret), "Int64");
    assert!(matches!(prog.func(twice).ret, Ty::Named(_)));
}
