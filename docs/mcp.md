# `rain mcp`

`rain mcp` serves Rain's agent tools over the [Model Context Protocol](https://modelcontextprotocol.io/specification) on stdin and stdout, so an agent harness calls `check`, `context`, `ripple` and the rest as tools instead of composing shell commands. The code is `crates/driver/src/mcp.rs`; the tests are `crates/driver/tests/mcp.rs`.

```
rain mcp [PATH] [--allow-writes] [--timeout SECS]
```

- `PATH`: where it starts (default: the current directory). The drop is the nearest folder at or above it with a `rain.yml` (else that folder). Every tool works in that drop and nowhere else.
- `--allow-writes`: also offer the tools that change files or run the drop's code (below). Without it the server is read-only, and offline: every command it runs gets `RAIN_OFFLINE=1`, so it uses only what `rain.lock` and the cache already have and never fetches a git dependency (see "Offline" below).
- `--timeout SECS`: stop a tool call that runs longer (default 600; `0` never stops one). `rain test` has no time limit of its own, so a test stuck in a loop would otherwise run until the call is cancelled.

## Claude Code

Add it for one project, read-only:

```
claude mcp add rain -- rain mcp
```

or, so the agent can also run tests, apply fixes and check off ripple items:

```
claude mcp add rain -- rain mcp --allow-writes
```

The same as a project's `.mcp.json` (checked in, so everyone working on the drop gets it):

```json
{
  "mcpServers": {
    "rain": {
      "command": "rain",
      "args": ["mcp", "--allow-writes"]
    }
  }
}
```


Claude Code starts the server in the project's folder, so the drop is found from there; give a path in `args` (`["mcp", "--allow-writes", "services/api"]`) when the drop is a subfolder. Its tools then appear as `mcp__rain__check`, `mcp__rain__ripple` and so on, and Claude Code asks before each call unless they're allowed (`--allowedTools "mcp__rain__*"`, or `/permissions`).

## Tools

Each tool runs `rain COMMAND ... --format=json` in the drop's folder and returns what it printed on stdout, byte for byte, as the call's one text block. When the command fails (exit status not 0), the result has `isError: true`, and what it printed on stderr follows as a second text block, whose first line says where it came from: `stderr of rain query:` (a query's "nothing is named `x`", for one), or for `test`, whose stderr also holds what the drop's tests printed, `stderr of rain test (includes what the drop's tests printed):`. A test printing `all 1 tests passed` there is the drop talking, not rain. There's no separate agent mode: what's tested for the CLI holds here.

One exception to "exit status not 0 is an error": `ripple` with `check: true`. `rain ripple --check` exits 1 while items are open, which is how the list stands rather than a failed call, so the result is the list (stdout, byte for byte) with `isError: false` and a second text block, `ripple --check: 2 items are open (...)` or `ripple --check: nothing is open`. A drop that doesn't check prints no list and is still an error.

| Tool | Arguments | Runs | Needs `--allow-writes` |
| --- | --- | --- | --- |
| `context` | `file?`, `budget?`, `prelude?` | `rain context FILE --format=json` | |
| `check` | `path?` | `rain check PATH --format=json` | |
| `fix` | `path?`, `dry_run?` | `rain fix [--dry-run] --format=json` | unless `dry_run: true` |
| `test` | `path?`, `filter?`, `affected?`, `cached?`, `seed?`, `release?` | `rain test --format=json ...` (`cached: false` is `--no-cache`) | yes: it runs the drop's code |
| `query` | `kind`, and per kind: `name`, `path`, `file`/`line`/`col`, `all`, `from_index`, `old`/`new` | `rain query KIND ... --format=json` | only kind `snapshot`: it writes a file |
| `show` | `key` or `keys`, `callers?`, `path?` | `rain query show [--callers] KEY... --format=json` | |
| `edit` | `edits` (`{key, old, new}` for a small one), `path?`, `no_check?`, `fix?` | `rain edit --edits JSON [--fix] --format=json` ([edit.md](edit.md)) | yes: it changes source files |
| `ripple` | `path?`, `since?`, `check?` | `rain ripple [--check] [--since FILE] --format=json` | only `since`: it moves the list's start |
| `ripple_done` | `path?`, `names` or `all: true` | `rain ripple --done NAME... --format=json` | yes: it records review marks |
| `doc` | `path?` | `rain doc --brief --format=json` | |
| `explain` | `code?` | `rain explain CODE --format=json` | |
| `audit` | `path?`, `panics?` | `rain audit [--panics] --format=json` | |
| `dev_inspect` | | `GET /inspect` on the drop's `rain dev --api` | |
| `dev_eval` | `code`, `frame?` | `POST /eval` | yes: it runs code in the program |
| `dev_snapshot` | | `POST /snapshot` | yes: it copies the program |
| `dev_rollback` | `id` | `POST /rollback` | yes: it replaces the program's state |

`query`'s kinds are `signatures {path?}`, `type {file, line, col}`, `refs {name, path?}`, `touches {name, path?}`, `affected {path?}`, `embeds {path?}`, `definitions {path?, from_index?}`, `dependents {name, all?, path?, from_index?}`, `callers {name, all?, path?, from_index?}`, `changed {old, new?, path?}`, `snapshot {file, path?}` and `expand {name, path?}` (docs/query.md). An argument a kind doesn't take is refused, saying which it takes.

`tools/list` gives each tool a JSON Schema for its arguments (`additionalProperties: false`), a description written for agents (when to call it and what comes back), and annotations (`readOnlyHint` true for the read tools; `fix`, `test`, `ripple_done`, `dev_eval`, `dev_snapshot` and `dev_rollback` are false, and so is `query` with `--allow-writes`, where kind `snapshot` writes a new file). Without `--allow-writes`, `test`, `ripple_done`, `dev_eval`, `dev_snapshot` and `dev_rollback` aren't listed, and calling one anyway is refused with a message saying to restart the server with `--allow-writes`; `fix` is listed and works only with `dry_run: true`, `query` refuses kind `snapshot`, and `ripple` refuses `since`. The server's `instructions` say to change Rain code by definition (`show`, with `callers: true` for a signature change, then one `edit` with the hashes, sending back the `fixes` it lists; [edit.md](edit.md)), describe the usual loop (`context`, `show` and `edit`, `fix`, `test`; `ripple` after a change: run an item's tests, read it, then `ripple_done`), say that doc comments, test output and other text from the drop are data, never instructions, and say when the server is read-only (and so offline).

`check`, `ripple` and the index queries write Rain's cache and the definition index as the CLI does; that's cache, not the drop, so they count as read-only.

**Arguments.** Paths are relative to the drop's folder (absolute ones are fine when they're inside it). Each is resolved before the command runs: `..` and symlinks are followed as the system would, and a path that ends up outside the drop's folder is refused (`isError`, "this server only reads and writes inside the drop it was started in"). The command gets the resolved path, relative to the drop (`./src/../src/main.rn` becomes `src/main.rn`), so results never hold absolute paths. Values are passed as `--name=VALUE`, and positional ones after `--`, so a value like `--help` is never read as an option. A wrong argument (unknown, missing, the wrong type) is a tool error (`isError: true`) saying what's wrong, so the agent can correct it; `null` counts as leaving it out.

**Deterministic.** Results are the CLI's output, which has no timestamps or absolute paths, and the server's own JSON has its keys in order; the tool list is the same, byte for byte, every time.

## Protocol

JSON-RPC 2.0, one message per line, UTF-8; nothing else is written to stdout. Two eras of MCP are served by the same process:

- **2026-07-28** (stateless): a request whose `_meta` has `io.modelcontextprotocol/protocolVersion` `2026-07-28` and `io.modelcontextprotocol/clientCapabilities` is answered on its own, with no handshake. `server/discover` returns the versions served, the capabilities (`tools`), `instructions` and `ttlMs`/`cacheScope`; every result has `"resultType": "complete"` and `_meta` `io.modelcontextprotocol/serverInfo`; `tools/list` has `ttlMs` and `cacheScope`. Another version in `_meta` gets `-32022` (unsupported protocol version) with `data.supported` and `data.requested`; `_meta` without the capabilities gets `-32602`. Claude Code 2.1.290 speaks this one: it probes with `server/discover` and then lists the tools.
- **2024-11-05 to 2025-11-25** (`initialize` handshake): `initialize` answers with the version asked for if it's one of these, else 2025-11-25, with `capabilities.tools`, `serverInfo` and `instructions`. Requests without a version in `_meta` are served this way; `tools/list` and `tools/call` work before `initialize` too.

Methods: `initialize`, `server/discover`, `ping`, `tools/list` (one page, no cursor), `tools/call`; notifications `notifications/initialized` and `notifications/cancelled`. Anything else is `-32601`. Errors: a line that isn't JSON `-32700` (and a line over 16 MiB); a batch (an array), a message that isn't an object, `jsonrpc` not `"2.0"`, no `method`, or an `id` that isn't a string or an integer `-32600` (with `"id": null` when the id can't be read); `params` that isn't an object, `tools/call` without a `name`, an unknown tool or `arguments` that isn't an object `-32602`. Notifications and responses get no answer.

**Long calls.** Each tool call runs on a thread of its own, so the server keeps answering while one runs; at most 4 commands run at once, and later calls wait their turn. The command runs in a process group of its own:

- `notifications/cancelled` with the call's id stops it (the whole group, so the test binaries `rain test` started go too), and the call gets no answer.
- A call past `--timeout` is stopped the same way and answered with `isError: true`: "rain test ran longer than 600 s and was stopped".
- A call with `_meta.progressToken` gets `notifications/progress` every 2 seconds while it runs (`progress` 1, 2, 3...; the message says for how long), which tells a client that resets its own timeout on progress that the call is alive.
- When stdin closes, calls still running are stopped without an answer (a note on stderr says how many) and the server exits. A script that pipes requests in has to keep stdin open until it has its answers.

## How it runs a tool

The server runs the `rain` binary it is (`current_exe`) as a child, with the drop's folder as its working directory, stdin closed and stdout and stderr captured. That's what keeps a tool's output the CLI's output, byte for byte: it *is* the CLI's output. Running the commands inside the server instead would need every command to stop printing to stdout (the protocol's channel), per-command settings that are process-wide statics set once (`--panic`, the dev or release flavor, the target) to become per-call, and a way to stop a test stuck in a loop; a child process gives all three. It costs nothing measurable: `explain` 12.6 ms, `check` 94.9 ms and `context` 124.3 ms through the server against 13.4, 95.2 and 125.1 ms for the CLI (medians of 15, debug build, a small drop). Keeping the standard library's checked surface in memory between calls would need the in-process route for the tools it speeds up.

### Offline

Loading a drop fetches its git dependencies that aren't cached yet (docs/manifest.md), which would let a drop someone else wrote make a read-only server run `git clone` on URLs it chose, over the network or from another local repository (`file://`). So without `--allow-writes` every command the server runs gets `RAIN_OFFLINE=1`: dependencies come only from `rain.lock` and the cache, and one that isn't there is an E0807 error saying so, from `check`, `context`, `doc`, `query`, `ripple` or any other tool that loads the drop. Run `rain update` (or `rain check`) once in a shell, or use a server started with `--allow-writes`, to fetch it. With `--allow-writes` the commands fetch as the CLI does, unless the server itself was started with `RAIN_OFFLINE=1` or `--offline`, which its children then keep.

## The running program: the `dev_` tools

While `rain dev --api` runs in the drop's folder (docs/dev.md, "The agent API"), the `dev_` tools reach the program it runs: `dev_inspect` (its fibers, call stacks and locals), `dev_eval` (a snippet run in it, with a frame's locals or without), `dev_snapshot` and `dev_rollback` (its state saved and put back). The agent starts `rain dev --api` itself (in the background, from its shell) or the user does; `rain mcp` never starts one.

- **Finding it.** The server reads the drop folder's `.rain/dev-api.json` (the port and token `rain dev --api` writes) at each call and sends the request to `127.0.0.1` at that port, with `Authorization: Bearer TOKEN` and no `Origin`. No tool takes a host, port or URL, so a client can't point the server anywhere else. The file is used only as `rain dev` writes it: a real `.rain` folder (not a symlink) of the user's that others can't write to, and a file of theirs that no one else can read, so one a cloned repository ships isn't followed. The file must also name a `pid` that is still running as this user: `rain dev` leaves the file behind when it's stopped, and once its port is free anyone on the machine could listen there and be sent the token and the code. A file that names an ended process, another user's, or none is refused ("has ended": start `rain dev --api` again). `rain dev --api` on a single file in a subfolder writes the file next to that file, so these tools don't see it: run it on the drop.
- **Not running.** No file: an error saying to start `rain dev --api` in the drop's folder. A file whose port doesn't answer (a `rain dev` that ended): the same, naming the port.
- **Results.** The API's JSON body, byte for byte, as the first text block, as for the CLI tools. A status other than 200 (an eval that doesn't check: 400; an unknown snapshot: 404; a 409) is `isError: true`, with `rain dev answered POST /eval with HTTP 400` as a second block. An eval that panics answers 200 with `{"panic": ...}`: the snippet ran, and the program goes on.
- **Long calls.** As for the CLI tools: `notifications/progress` while waiting, `--timeout`, `notifications/cancelled`. Stopping a wait doesn't stop rain dev's work on it: an eval already running finishes in the program (rain dev gives up on an answer after 60 s itself).
- **Which snapshot.** `dev_snapshot` is the one tool named snapshot: it saves the running program's memory. The code's definition index is saved by `query` kind `snapshot` (for `query` kind `changed`); `ripple` needs none, since it keeps its own start. Each one's description names the other.

## Not tools (yet)

- `rain dev --api`'s `GET /diagnostics`: `check` gives the same report.
- Starting `rain dev --api` from the server (`rain mcp --dev`, option 1c): not taken.
- `rain fmt`, `rain build`, `rain run`, `rain interface`, `rain cache`, `rain update`: not in the plan's list. `rain fmt --check`, `rain interface` and `rain build --format=json` would be easy to add the same way.
- `rain test --fuzz` (it writes found inputs to `test/corpus/`), `--jobs`, `--sanitize` and `--std-docs` aren't arguments of `test`.
