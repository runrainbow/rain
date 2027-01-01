<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/rain-dark.svg">
  <img alt="Rain" src="docs/images/rain-light.svg" width="440">
</picture>

A readable programming language, built for agents

[runrain.dev](https://runrain.dev) · [Getting started](GETTING-STARTED.md) · [Language reference](SPEC.md)

</div>

Rain reads like Ruby and compiles to a small native program. There is no garbage collector and there are no lifetimes to write. The compiler checks who owns each value, and its errors say how to fix them.

```ruby
enum Forecast
  Clear
  Rain(mm : Int64)
end

def forecast(mm : Int64) : Forecast
  expects mm >= 0
  mm == 0 ? Forecast::Clear : Forecast::Rain(mm)
end

def advice(sky : Forecast) : String
  case sky
  in Clear then "Leave the umbrella."
  in Rain(mm) then "Take it: #{mm} mm on the way."
  end
end

test "rain means umbrella" do
  assert advice(forecast(12)) == "Take it: 12 mm on the way."
end

puts advice(forecast(0))
```

> [!WARNING]
> **Rain is very early. Expect breaking changes** to the language and the standard library before 1.0.
>
> It still needs a full security review by outside experts. Until that's done, don't put it in front of untrusted traffic.

## Why Rain

- **Edits show up at once.** `rain dev` swaps changed functions into the running program.
- **It knows what a change affects.** `rain ripple` lists the code to look at after an edit, and `rain test --affected` runs only the tests it can reach.
- **Errors come with fixes.** `rain fix` applies the ones that are certain, and `rain explain E0301` explains any code.
- **Dependencies ask first.** A package can't use the network, files or C code unless your `rain.yml` grants it.
- **Contracts.** `expects` and `ensures` state what a function needs and promises. Rain proves the simple ones and checks the rest while the program runs.
- **Concurrency without `async`.** Fibers, channels and scopes, in code that reads from top to bottom.

## Install

On a Mac with Apple silicon, or Linux on ARM or x86-64:

```bash
curl -fsSL https://runrain.dev/install.sh | sh
```

It puts `rain` in `~/.rain/bin` and needs no `sudo`. Rain links programs with your computer's C compiler: on a Mac, `xcode-select --install` gives you one. Web programs need OpenSSL 3 (`brew install openssl@3`, or `libssl-dev` on Debian and Ubuntu).

Then make a project and run it:

```bash
rain new greeter && cd greeter && rain run
```

Use `rain dev` instead while you work: it stays running and picks up each change when you save.

[GETTING-STARTED.md](GETTING-STARTED.md) has building Rain from source, a web server and the rest.

## What works today

| | |
| --- | --- |
| macOS, Apple silicon | Yes |
| Linux, ARM and x86-64 | Yes |
| Windows | Not for `rain` itself; it can build simple Windows programs |
| WebAssembly | Yes, for programs that don't need fibers or sockets |
| Editor support | Not yet |
| Package registry | Not yet; dependencies are folders or Git repositories |

The standard library has HTTP, TLS, JSON, YAML, CSV, MySQL, PostgreSQL, compression, crypto, big numbers and more.

## In this repository

- `crates/`: the compiler, in Rust
- `selfhost/`: the compiler again, in Rain. It compiles itself
- `std/` and `runtime/`: the standard library and the runtime
- `docs/`: how the tools work
- `tests/`: programs the compiler must accept, refuse and run

`cargo test` runs all of it; [docs/testing.md](docs/testing.md) explains the test files.

## License

[Apache 2.0 with the Runtime Library Exception](LICENSE): programs you build with Rain don't need to credit it. Copyright 2026 Ark Network, Inc. [NOTICE](NOTICE) lists others' work in the repository.

Rain and the Rain logo are trademarks of Ark Network, Inc.

Rain's standard library began partly as a port of [Crystal](https://crystal-lang.org)'s and has since been rewritten. Thank you to the Crystal team.
