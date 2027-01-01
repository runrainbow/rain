# Getting started with Rain

How to install Rain as it is today and start building programs with it. Tested on macOS with Apple silicon and on Linux (Ubuntu 26.04, ARM), last on 2026-12-31. `rain` itself doesn't run on Windows yet; it can build simple Windows programs (docs/native.md).

## The quick way

```bash
curl -fsSL https://runrain.dev/install.sh | sh
```

It puts a ready-made `rain` in `~/.rain/bin`, with LLVM inside, for Macs with Apple silicon and Linux on ARM and x86-64. You still need a C compiler (`xcode-select --install` on a Mac), and OpenSSL 3 for web programs. Then go on at [your first project](#3-your-first-project).

The next two steps build Rain from source instead.

## 1. Install what Rain needs

**macOS:**

```bash
xcode-select --install
```

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

```bash
brew install llvm@22 openssl@3 zstd
```

- Xcode's command-line tools give the C compiler (Rain links programs with it) and `git` (for git dependencies).
- Rust builds the compiler. rustup installs the version `rust-toolchain.toml` pins (1.99) the first time you build.
- LLVM 22 is needed to build `rain` and to run it: `rain` uses Homebrew's `libLLVM`, so keep `llvm@22` installed. `.cargo/config.toml` points the build at `/opt/homebrew/opt/llvm@22`.
- OpenSSL 3 is for the `tls` and `http` drops, zstd for the `zstd` drop. zlib and SQLite come with macOS.

**Linux (Ubuntu):** LLVM 22 from [apt.llvm.org](https://apt.llvm.org) (`llvm-22-dev`), `clang`, `git`, `libssl-dev`, `zlib1g-dev` and `libzstd-dev`, plus Rust from rustup as above. Before building, tell the build where LLVM is:

```bash
export LLVM_SYS_221_PREFIX=/usr/lib/llvm-22
```

**For WebAssembly** (optional): `brew install lld wasi-libc wasi-runtimes wasmtime` (docs/native.md). If that upgrades Homebrew's `llvm`, install `llvm@22` again.

## 2. Build `rain`

From this folder:

```bash
cargo build --release -p rain_driver
```

The compiler is `target/release/rain`. Put it on your `PATH`, for example:

```bash
ln -s "$PWD/target/release/rain" /usr/local/bin/rain
```

`rain --version` says which Rain a binary is: the commit it was built from and that commit's date (`rain 0.1.33 (e7ad1e2 2026-11-23)`; `-dirty` after the hash when tracked files had uncommitted changes then). If a program fails in a way the language on `main` shouldn't, compare it with `git log -1` before suspecting the language: a `target/release/rain` built days ago doesn't know newer features.

Optionally, once:

```bash
rain setup
```

`rain setup` compiles the standard library and the runtime into the cache (`~/.cache/rain`, or `$RAIN_CACHE_DIR`) ahead of time. You can skip it: a program's first build does the same work, and `rain dev` says so (`rain dev: compiling the standard library first (it's cached after this)`), as do `rain run`, `rain build` and `rain test` in a terminal. The same happens once after building a new `rain`.

## 3. Your first project

A project is a *drop*: a folder with a `rain.yml` and its code in `src/`. `rain new` makes one:

```bash
rain new greeter
cd greeter
```

That writes four files:

- `rain.yml`, the drop's name and edition:

  ```yaml
  name: greeter
  edition: "2026"
  ```

- `src/main.rn`, the program (a drop with `src/main.rn` is a program):

  ```ruby
  def greeting(name : String) : String = "Hello, #{name}!"

  test "greets by name" do
    assert greeting("Rain") == "Hello, Rain!"
  end

  puts greeting("world")
  ```

- `AGENTS.md`, the commands a coding agent gets the most from.
- `.gitignore`, for build output (`bin/`) and `rain dev --api`'s token (`.rain/`).

In `greeter/`:

| Command | Does |
| --- | --- |
| `rain check` | Syntax, names and types; the fastest feedback |
| `rain run` | Builds a dev build and runs it (`Hello, world!`) |
| `rain test` | Runs the `test` blocks and the doc examples |
| `rain dev` | Runs the program and swaps edited code in while it runs (docs/dev.md) |
| `rain build` | An optimized binary, `bin/greeter` |
| `rain fmt` | Formats the code; there's one style and no options |
| `rain fix` | Applies the fixes errors suggest |
| `rain explain E0301` | Explains an error code |

`rain new --lib shared` makes a library instead: other drops require it, and its entry file is `src/` plus its name, `src/shared.rn`, with no top-level code. Its `greeting` has a doc comment with an example, which `rain test` runs as a test, checking the `# =>` value; in a library, a public function without one gets warning L0004.

A single file works without a `rain.yml`: `rain run hello.rn`.

## 4. A web server

A drop that uses the network lists it under `capabilities` (SPEC §12): the compiler checks what each drop's code may do.

`hello_web/rain.yml`:

```yaml
name: hello_web
edition: "2026"
capabilities: [net]
```

`hello_web/src/hello_web.rn`:

```ruby
require "http"

server = Http::Server.new { |req| Http::Response.text("Hello from Rain") }
puts "Listening on http://localhost:8080"
result = server.listen(8080)
puts "can't listen on 8080: #{result.message}" if result.is_a?(IoError)
```

`rain dev` in `hello_web/`, then open http://localhost:8080. Edit the text while it runs and the next request answers with the new one. `examples/hit_counter.rn` shows state shared between requests.

## 5. Dependencies

Other drops come from a folder or a git repository, listed in `rain.yml` with the capabilities you grant them:

```yaml
dependencies:
  json_parser:
    path: ../json_parser
  http_client:
    git: https://example.com/http_client
    tag: v1.2.0
    capabilities: [net]
```

`rain.lock` records the exact commits; commit it. `rain update` fetches again. The standard drops (`http`, `json`, `yaml`, `tls`, `csv`, `mysql`, `postgres`, `uuid`, `digest`, `log` and more) come with `rain`: just `require` them. docs/manifest.md has every field.

## 6. Learning the language

- **SPEC.md** is the reference: the language and the standard library.
- **`rain doc --brief`** lists every public signature of a drop; **`rain context FILE`** shows what a file can use from its requires, with docs. Both are made for agents and work as well for people.
- **`rain explain`** lists every error code; each has an explanation.

## What's missing today

- No editor support: the language server (`rain lsp`) is planned but not built, and there's no syntax highlighting.
- No package registry: dependencies are folders or git repositories.
- macOS on Apple Silicon is tested on every change; Linux in a VM. `rain build --target x86_64-pc-windows-gnu` (or `aarch64-pc-windows-gnu`) builds a Windows program with llvm-mingw, for now without fibers, sockets, files, `ENV` or running other programs (docs/native.md, "Windows"). `rain` itself doesn't run on Windows.
