//! `rain new`: a new drop with a starter program or library that passes
//! `rain check` and `rain test` as written.

use std::path::Path;
use std::process::ExitCode;

/// Creates the drop at `path` (a folder that doesn't exist yet, or is
/// empty), named after the folder: a program (`src/main.rn`), or with
/// `lib` a library (`src/NAME.rn`).
pub fn new(path: &Path, lib: bool) -> ExitCode {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        eprintln!("error: give the new drop's folder, such as `rain new greeter`");
        return ExitCode::from(2);
    };
    if let Err(e) = check_name(&name) {
        eprintln!("error: {e}");
        return ExitCode::from(2);
    }
    if path.exists() {
        let empty = std::fs::read_dir(path).is_ok_and(|mut d| d.next().is_none());
        if !empty {
            eprintln!(
                "error: `{}` already exists and isn't an empty folder",
                path.display()
            );
            return ExitCode::from(1);
        }
    }
    let entry = if lib {
        format!("src/{name}.rn")
    } else {
        "src/main.rn".to_string()
    };
    let files = [
        ("rain.yml".to_string(), manifest(&name)),
        (entry.clone(), if lib { library() } else { program() }),
        ("AGENTS.md".to_string(), agents(&name, &entry, lib)),
        (".gitignore".to_string(), IGNORE.to_string()),
    ];
    for (file, text) in &files {
        let p = path.join(file);
        let written = p
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&p)
            })
            .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
        if let Err(e) = written {
            eprintln!("error: can't write {}: {e}", p.display());
            return ExitCode::from(1);
        }
    }
    let kind = if lib { "library" } else { "program" };
    let listed: Vec<&str> = files.iter().map(|(f, _)| f.as_str()).collect();
    println!("Created the {kind} {name} ({})", listed.join(", "));
    println!();
    println!("  cd {}", path.display());
    if lib {
        println!("  rain test");
    } else {
        println!("  rain dev");
    }
    ExitCode::SUCCESS
}

/// Why `name` can't name a new drop, if it can't.
fn check_name(name: &str) -> Result<(), String> {
    if !crate::manifest::is_snake_case(name) {
        let fixed = crate::manifest::to_snake_case(name);
        return Err(if crate::manifest::is_snake_case(&fixed) {
            format!(
                "a drop's name is snake_case: `{name}` would be `{fixed}`, as in `rain new {fixed}`"
            )
        } else {
            format!(
                "a drop's name is snake_case (letters, digits and `_`, starting with a letter), not `{name}`"
            )
        });
    }
    if name == "core" || crate::core::is_std_drop(name) {
        return Err(format!(
            "`{name}` is a standard drop's name; `require \"{name}\"` would be ambiguous, so pick another"
        ));
    }
    if name == "main" {
        return Err(
            "`main` can't name a drop: `src/main.rn` is a program's entry file, so pick another"
                .to_string(),
        );
    }
    Ok(())
}

fn manifest(name: &str) -> String {
    format!("name: {name}\nedition: \"2026\"\n")
}

fn program() -> String {
    "\
def greeting(name : String) : String = \"Hello, #{name}!\"

test \"greets by name\" do
  assert greeting(\"Rain\") == \"Hello, Rain!\"
end

puts greeting(\"world\")
"
    .to_string()
}

fn library() -> String {
    "\
# Says hello to `name`.
#
# ```rain
# greeting(\"Rain\") # => \"Hello, Rain!\"
# ```
def greeting(name : String) : String = \"Hello, #{name}!\"

test \"greets by name\" do
  assert greeting(\"Rain\") == \"Hello, Rain!\"
end
"
    .to_string()
}

/// The language in brief, for agents that know Ruby but not Rain:
/// one program that compiles and runs (`rain new`'s test runs it), covering
/// what agents tripped on in `eval/agents/`.
const PRIMER: &str = include_str!("agents_primer.rn");

/// Notes for coding agents: the commands that give them the most, and the
/// language in brief.
fn agents(name: &str, entry: &str, lib: bool) -> String {
    let what = if lib {
        "A Rain library: other drops list it under `dependencies:` in their rain.yml and `require` it."
    } else {
        "A Rain program."
    };
    let run = if lib {
        "- `rain test`: the `test` blocks and the doc examples (every public declaration needs one, warning L0004; `doc_examples: false` in rain.yml turns the warning off).\n"
    } else {
        "- `rain test`: the `test` blocks.\n\
         - `rain run`: build and run the program.\n\
         - `rain dev --api`: run it and swap edited functions in while it runs; the agent API (inspect, eval, snapshot, rollback) is on 127.0.0.1, its port and token in `.rain/dev-api.json`.\n"
    };
    format!(
        "# {name}\n\
         \n\
         {what}\n\
         \n\
         ## Commands\n\
         \n\
         - `rain check`: syntax, names and types, the fastest feedback (`--format json` for machine-readable errors).\n\
         - `rain fix`: apply every fix the errors and warnings suggest, such as taking out a `.clone` that isn't needed (L0010).\n\
         - `rain explain CODE`: what an error code means and how to fix it.\n\
         - `rain context FILE`: what FILE's requires offer, signatures and docs, and what each function touches (`# touches: fs.read, net`; `--budget TOKENS` to fit a prompt).\n\
         - `rain query touches NAME`: the calls that make a function touch files, the network, the environment, processes or C (`Type.method`, `Type#method`).\n\
         {run}\
         - In `rain test`, each test has files of its own in memory (it reads the drop's files; what it writes stays in memory), a fixed clock, seeded random bytes and an empty environment; `File.use_real`, `Time.use_real_clock`, `Random.use_real_source` and `ENV.use_real` give it the real ones.\n\
         - `rain fmt`: format the code (one style, no options).\n\
         \n\
         ## Editing\n\
         \n\
         Change Rain code by definition, not by replacing text in files:\n\
         \n\
         - `rain query show KEY... --format json`: each definition's text, from its doc comment to its `end`, and its hash (`greeting/1`, `Cart#total/0`, `Cart`); `--callers` adds every call site's text and hash.\n\
         - `rain edit --edits JSON --format json`: replace, remove or add definitions (`[{{\"key\": \"greeting/1\", \"expect\": \"HASH\", \"text\": \"...\"}}]`), all or nothing, only if each is still what `show` gave; a stale one comes back with its current text and hash. It checks the drop and lists the fixes it offers as edits in `fixes` (`--fix` applies them).\n\
         - A small change needs no JSON or hash: `rain edit --def KEY --old TEXT --new TEXT` replaces TEXT inside that one definition (it must be there once; `--all` for each).\n\
         - To rename a type, function, method or constant, run `rain rename OLD NEW` (`rain rename Cart Basket`, `rain rename Cart#total sum`). Never rename with `sed` or by editing each file: a text search also changes other things with the same name, and misses some uses. It updates every use, checks the drop, and lists the comments and strings that still say the old name.\n\
         - With `rain mcp --allow-writes`, the `show` and `edit` tools do the same.\n\
         \n\
         ## Layout\n\
         \n\
         - `rain.yml`: the drop's name, edition, capabilities and dependencies.\n\
         - `{entry}`: the entry file.\n\
         \n\
         ## Rain in brief\n\
         \n\
         Rain reads like Ruby, with types and stricter rules. This program compiles and runs; \
         `rain context {entry} --prelude` lists the standard library's types and methods.\n\
         \n\
         ```rain\n\
         {PRIMER}\
         ```\n"
    )
}

/// Build output, and `rain dev --api`'s token, which must not be committed.
const IGNORE: &str = "# Build output, and rain dev's agent API token.\n/bin/\n/.rain/\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(check_name("greeter").is_ok());
        assert!(check_name("weather_app2").is_ok());
        assert!(check_name("my-app").unwrap_err().contains("`my_app`"));
        assert!(
            check_name("WeatherApp")
                .unwrap_err()
                .contains("`weather_app`")
        );
        assert!(check_name("json").is_err());
        assert!(check_name("core").is_err());
        assert!(check_name("main").is_err());
    }
}
