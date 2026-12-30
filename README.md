# susuharai

Find what is filling your disk, what is safe to delete, and why.

Most disk analyzers show *what is big*. susuharai also tells you *whether you
can delete it*, *why*, and *how*, and it is built so that an AI agent can
read the same information and help you decide.

> [!NOTE]
> Early prototype. The core, the CLI with history, alerts and an MCP server,
> and a first GPUI desktop app work; expect rough edges (see
> [Roadmap](#roadmap)).

### The name

*Susuharai* (煤払い) is the Japanese year-end ritual of sweeping the soot and
dust that gathered over the year from ceilings and household shrines, so the
new year starts clean. More than a chore, it is a habit of noticing what has
piled up and letting it go. susuharai tries to make that easy for your disk.

## Quick start

```sh
cargo build --release
susuharai scan ~/Develop            # largest entries
susuharai suggest ~/Develop         # what can go, with safety levels
susuharai clean ~/Develop           # preview only
susuharai clean ~/Develop --apply   # delete "safe" items for good
susuharai snapshot ~/Develop        # save sizes to the history
susuharai diff ~/Develop            # what grew since a week ago
```

### Desktop app

There are no published downloads yet. On Windows, build an installer with:

```powershell
.\packaging\windows\build.ps1   # needs NSIS: winget install NSIS.NSIS
```

It writes `target\installer\susuharai-<version>-x64-setup.exe`, which installs
the app for the current user (no administrator rights needed) with Start menu
and desktop shortcuts and an entry in Windows' installed apps list. The
installer holds the desktop app only, not the `susuharai` command, and is not
signed.

To run the app without installing it:

```sh
cargo run -p susuharai-gui --release -- ~/Develop   # default: your home directory
```

A treemap of the folder, two levels deep. Suggested items are green
(`safe`) or amber (`review`), and every folder shows how much of it can be
deleted, as a label and a green bar along its bottom edge. Click a folder to
zoom in, use the breadcrumbs or **Up** to go back, and click a suggestion in
the side panel to jump to it.

While a scan runs, the window shows an estimated percentage, and the treemap
and the suggestions fill in as folders are read. You can already look around;
selecting and deleting start when the scan is done, because sizes can still
change until then.

To clean, tick the suggestions you want gone (`safe` ones start ticked;
`danger` ones cannot be ticked) and press **Delete …**. A dialog lists
exactly what will be deleted before anything happens. Items are deleted
permanently rather than moved to the trash, so the space is freed at once.
The app rescans when you close the result.

Set `SUSUHARAI_DISPLAY=secondary` (or a display index such as `1`) to open
the window on another display without taking focus.

The workspace pins Rust 1.100.1 in `rust-toolchain.toml`; GPUI 0.3 does not
build on older compilers.

### Suggestions

Every suggestion carries:

| field | meaning |
|---|---|
| `safety` | `safe` (regenerated automatically), `review` (probably unneeded, you decide), `danger` (shown, never cleaned) |
| `regenerable` | whether a tool recreates it (a build, `npm install`, …) |
| `idle_days` | days since anything inside was modified (`0` means it is in use) |
| `reason` / `how_to_clean` | plain-language explanation and the recommended way to clean |

`clean` never deletes without `--apply`, deletes permanently unless `--trash`
is given (the trash frees no space until it is emptied), cleans only `safe`
items unless `--include-review` is given, and never cleans `danger` items.

## History

`susuharai snapshot <path>` saves the sizes of the folders and files of
1 MiB or more, down to three levels below the path. `susuharai history <path>`
lists the snapshots, and `susuharai diff <path>` shows what grew or shrank
since the snapshot taken a week before the newest (`--since <days>` to change
that). Snapshots live in `%LOCALAPPDATA%\susuharai` on Windows,
`~/Library/Application Support/susuharai` on macOS and
`~/.local/share/susuharai` elsewhere; set `SUSUHARAI_DATA_DIR` to move them.
The newest 400 per path are kept.

## Watch and alerts

`susuharai watch <path>` takes a snapshot and raises an alert, as a desktop
notification and in its output, when the drive has less than 10% free
(`--min-free-percent`, or `--min-free-gib`) or the path grew by 10 GiB or more
within a day (`--growth-gib`, `--growth-days`). Add `--install` to run it on
a schedule (`--every daily` or `hourly`) with the same thresholds: it
registers a Task Scheduler task on Windows, a launchd agent on macOS or a
systemd user timer on Linux. `--uninstall` removes it.

```sh
susuharai watch ~ --install --every daily
```

## Rules

Knowledge about what is safe to delete lives in TOML rules, not in code, so
anyone can add one. The built-in set is in
[`crates/core/rules/builtin.toml`](crates/core/rules/builtin.toml); pass your
own with `--rules my-rules.toml` (your rules take precedence). The desktop app
takes the same option, and its **Rules…** button adds rule files while it
runs; an invalid file is reported in the window.

```toml
[[rule]]
id = "rust-target-profile"
name = "Rust build output"
category = "build-artifact"
safety = "safe"
regenerable = true
reason = "Compiled output of a Cargo project. The next build recreates it."
[rule.match]
suffix = ["target/debug", "target/release"]
markers = ["../../Cargo.toml"]   # only inside real Cargo projects
not_inside = ["node_modules"]    # not what an installed package ships
```

`ancestor_markers` looks for a file in any folder above the match (but not in
your home directory). The `node-modules` rule uses it to find a lock file or
`.git`, so the dependencies of installed apps, editor extensions and global
tools are never suggested.

## Designed for AI agents

susuharai treats an AI agent as a first-class user, next to the GUI and the
CLI. The principles:

1. **Everything is data.** Every command accepts `--json`. Each JSON document
   has a `schema` field (`susuharai/suggest/v1`, …) and changes only with a new
   version, so agents and scripts can rely on it.
2. **Explanations travel with the data.** `reason`, `safety`, `regenerable`
   and `idle_days` let an agent reason about a suggestion and explain it to
   you, instead of guessing from a path.
3. **The agent proposes, you decide.** Deleting needs an explicit `--apply`,
   and without it you only see a preview; `danger` is never cleaned. The MCP
   server's tools are read-only unless it runs with `--allow-clean`, and even
   then its `clean` tool only deletes the items of a plan from `preview_clean`.
4. **Context sized for a model.** `susuharai agent-context <path>` summarizes
   the drive, the largest folders, suggestions and growth in a compact form
   that fits an agent's context window (`--json` for the same as data).
5. **Rules are shared knowledge.** When an agent finds a new kind of
   disposable data, it can write a rule; `susuharai rules` validates it, and it
   can be contributed upstream.

### MCP server

`susuharai mcp` speaks the Model Context Protocol on stdin and stdout. Its
tools (`agent_context`, `scan`, `suggest`, `history`, `diff`, `rules`) return
the same JSON documents as the CLI. For Claude Code:

```sh
claude mcp add susuharai -- susuharai mcp
```

Without MCP, give an agent the JSON directly:

```sh
susuharai agent-context ~ --json > context.json
```

## Architecture

```
crates/
  core/   scanner, rule engine, suggestions, cleanup, treemap layout (no UI)
  cli/    `susuharai` command (clap)
  gui/    desktop app (GPUI): treemap + suggestion panel
packaging/
  windows/  installer for the desktop app (NSIS)
```

The core is UI-independent: the GUI, the CLI and the MCP server are thin
layers over the same data.

## Roadmap

- [x] GPUI desktop app: treemap and explained suggestion list (prototype)
- [x] Clean from the desktop app (preview, then delete)
- [x] `watch`: scheduled scans (Task Scheduler / launchd / systemd timer)
- [x] Alerts: low free space and sudden growth, as OS notifications
- [x] Scan history and diffs ("what grew this week")
- [x] `susuharai mcp`: MCP server for AI agents; `agent-context`
- [x] Hard-link aware sizes (pnpm stores and package caches are counted once)
- [ ] Faster scanning on NTFS by reading the MFT (needs administrator rights)
- [x] More rules: Gradle, Maven, Python venvs, pip, Go, Cargo registry, Yarn,
      pnpm, JS framework caches, Xcode, Docker, browser caches
      (WSL disks are covered by the virtual-disk rule)

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
