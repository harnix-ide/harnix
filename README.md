<p align="center">
  <img src="crates/harnix-desktop/assets/harnix-icon.png" width="96" alt="Harnix">
</p>

# Harnix

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml/badge.svg)](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

**Harnix is an agent-first, native cross-platform IDE built with Rust and Rune.** You and a coding agent edit code, run tests and review patches in the same workspace, locally or over SSH.

## Why Harnix?

- **Agent first, editor on demand.** Open a project and the agent conversation takes center stage. Describe a task and follow its progress there. Open the panel on the right to read code, review a diff or make edits yourself. Opening a single file takes you straight to the lightweight editor by default.
- **“Everything is a plugin” is the design goal.** Even built-in features can register commands through a common interface. Search the command palette for “Document Word” to run the [document statistics module](crates/harnix-workspace/src/modules.rs). Today, Harnix supports first-party modules compiled into the app. Third-party plugins, a public SDK and a marketplace are [planned for V2](docs/requirements/plugins.md).
- **Native Rust core.** The editor and server compile to native code. Rust’s ownership checks catch memory safety errors at compile time without requiring a garbage collector. For local UTF-8 files over 1 MiB without a byte order mark, the [editor](crates/harnix-editor/src/document.rs) shows the first 256 KiB while it loads the rest in the background.
- **Rune draws the desktop UI on the GPU.** The app runs without an embedded browser. The [code view](crates/harnix-desktop/src/ui.rs) builds rows near the viewport and reuses unchanged rows. Scrolling through 100,000 lines doesn’t require laying out the entire file on every frame.

In a [100,000-line editor prototype on macOS](docs/spikes/track-2-report.md), Rune’s p95 CPU time per frame was **8.89 ms** while scrolling and **10.94 ms** while typing. The benchmark ran headlessly and excluded GPU rendering and display time.

| When this happens | What Harnix does |
| --- | --- |
| **You and the agent edit the same file** | The editor tells the agent which files have unsaved changes. Even in Execute mode, edits to your unsaved `src/lib.rs` or to build scripts like `build.rs` require your approval. If the file on disk changes before approval, the server blocks the write. [Patch approval tests](crates/harnixd/tests/m4a_agent.rs) |
| **SSH drops halfway through a test run** | The remote `harnixd` owns the terminal process. As long as the daemon and process are still running, reconnecting reattaches you to the same terminal with its shell environment intact. [Reconnect test](docs/reports/M3-remote-report.md) |
| **You want to undo the edits but keep the investigation** | For turns with a pre-edit snapshot, restore just the code and keep the conversation. You can also rewind just the conversation or fork it from an earlier message. Snapshots live outside your repository and add no commits to its history. [Session recovery](docs/reports/M4b2c-session-compaction-report.md) |
| **You want a different model to review the code** | Choose separate providers, models and fallbacks for implementation and review. Use `/role reviewer` in the same session. By default, Harnix warns you if both roles use the same model. [Model routing](docs/reports/M4b2d-role-routing-report.md) |

[Quick start](#quick-start) · [Offline UI prototype](docs/design/ui-prototype-v3.html) · [Project status](#status) (M4b-2e, pre-1.0)

## Features

The desktop client (`harnix`) uses `rune` for rendering and input. The server (`harnixd`) manages files, language servers, Git, terminals and the agent on your machine or a remote host. Lightweight mode opens a single file without starting a server.

- **Choose which edits need review.** Use `/mode advisor` to queue proposed file changes and `/diff` to inspect them. In `/mode execute`, the agent takes a snapshot before writing ordinary source edits. The server checks an HMAC to verify that the patch it applies matches the version you approved.
- **Limit command permissions.** If a test needs a scratch directory, you can grant that specific permission. Commands pass through six permission checks and can access package caches through a read-only proxy. OS sandbox backends are available on macOS and Linux. By default, commands that require a sandbox are blocked when it is unavailable. Harnix redacts and encrypts audit records and lets you verify their integrity. [Sandbox grant example](docs/reports/M4b2e-diff-grant-report.md)
- **Work remotely.** One system `ssh` tunnel carries workspace commands, terminal traffic, resumable file transfers and bidirectional port forwarding. Standalone SFTP works on hosts without `harnixd`.
- **Give the agent context.** Reference a line range with `@path:10-40` and connect tools through MCP. After `/compact` summarizes a long conversation, the original messages remain searchable. Harnix supports OpenAI-compatible endpoints and the native Anthropic API.
- **Edit and navigate.** Use the file tree, command palette, Tree-sitter highlighting, GFM Markdown preview, Git diffs and conflict tools, ripgrep search, and per-workspace language servers for Rust, Go, TypeScript/JavaScript and Python.

## Quick start

### Requirements

- [rustup](https://rustup.rs) — the repo pins Rust 1.100.1 in `rust-toolchain.toml`, so `cargo` selects the right toolchain automatically.
- `rg` (ripgrep) on `PATH` — the server uses it for full-text search.
- A system `ssh` client — only needed for remote workspaces.
- `git` — needed for the Git integration features.

### Build from source

```sh
cargo build --release -p harnix-desktop -p harnixd --bins
```

This produces `target/release/harnix` (desktop client) and `target/release/harnixd` (server). Keep both binaries in the same directory: locally, the client finds and launches the sibling `harnixd` for you.

### Run

```sh
target/release/harnix <path>                # open a file or folder (local workspace)
target/release/harnix <file> --lite         # lightweight single-file mode, no server
target/release/harnix --ssh <host> <path>   # remote workspace over the system ssh client
target/release/harnix --check-connect       # smoke test: start the bundled server and handshake
```

### Prebuilt test packages

The `Package desktop` workflow (`.github/workflows/package.yml`) builds test packages for macOS (Apple Silicon and Intel) and Windows x64. Run it from **Actions → Package desktop → Run workflow**, or push a `v*` tag, then download the zip from the run's artifacts. Tag builds also attach the zip files to the corresponding GitHub Release. These are test builds only: macOS packages carry a temporary local signature and are not notarized; Windows binaries are unsigned. Details: [docs/design/security-and-ops.md](docs/design/security-and-ops.md).

## Project layout

Eight crates make up the workspace:

| Crate | What it does |
| --- | --- |
| `crates/harnix-core` | Text position conversion (byte offsets ↔ line / UTF-16 columns) |
| `crates/harnix-theme` | UI colors and layout tokens |
| `crates/harnix-protocol` | yamux + protobuf protocol and runtime info files |
| `crates/harnix-editor` | Editor kernel, file backend, Tree-sitter highlighting, GFM Markdown preview |
| `crates/harnix-workspace` | Multi-language dictionaries, command palette, keymaps, file tree, three-level configuration, L1 module host |
| `crates/harnix-agent` | Single-agent advisor kernel: provider adapters, OS sandbox, encrypted audit, shadow snapshots |
| `crates/harnixd` | Headless server: ripgrep search, Git, persistent PTY, isolated LSP, agent runtime |
| `crates/harnix-desktop` | `rune` desktop shell: agent view, editor, approval/audit drawers, lightweight single-file mode |

Experiment and spike code lives in `experiments/`, outside the workspace, until an ADR approves promoting it into a crate. Packaging helpers are in `scripts/`; CI and packaging workflows are in `.github/workflows/`.

## Documentation

- Open the [workbench prototype](docs/design/ui-prototype-v3.html) locally in a browser to try file review, SSH terminals and the mobile layout. It uses simulated data and runs offline. See the [UI design](docs/design/ui-architecture.md) for details.
- Start at [docs/requirements.md](docs/requirements.md) — the index page of the split specification.
- Module requirements in `docs/requirements/`, technical design in `docs/design/`, decisions D01–D69 in [docs/decisions.md](docs/decisions.md), history in [docs/history.md](docs/history.md).
- Milestones, exit criteria, and scope cuts: [docs/requirements/milestones.md](docs/requirements/milestones.md).
- CI, packaging, and GitHub operations: [docs/design/security-and-ops.md](docs/design/security-and-ops.md).

## Development

The three commands below mirror CI exactly and must pass before committing:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

Commits require a DCO sign-off (`git commit -s`); see [CONTRIBUTING.md](CONTRIBUTING.md).

## Status

Completed in order: M-1a/M-1b spikes, M0 workspace and protocol foundation, M1 editor kernel, M2 LSP/Git/PTY/search/configuration foundations, M2.5 internal dogfooding, M3 remote SSH development, M4a agent advisor first release, M4b-1 daily-driver agent, and the M4b-2 agent completion line (MCP hosting, tool chain and `@`/`/` composer input, compaction and session rewind, role model routing, diff review and grant-upgrade loop). Acceptance reports are kept in `docs/reports/`.

The [desktop release plan](docs/requirements/desktop-release.md) starts with everyday editing, file safety and workspace recovery. Phase two covers public testing on macOS first, followed by stable releases for each platform that passes device testing. Phase three covers the web/PWA mobile client, a manual updater with signature verification, local Ollama tuning, graphical debugging and internal plugin documentation.

macOS is the primary development platform. CI runs workspace checks on Linux. The packaging workflow checks the macOS and Windows builds. Full device testing on Windows and Linux is still pending.

## Naming

Harnix uses `harnix` for the client, `harnixd` for the server and `.harnix/` for project configuration. Keep workspace trust settings in `.harnix/workspace.toml` local to your machine. The [repository](https://github.com/harnix-ide/harnix) uses the `harnix-*` crate prefix. All crates set `publish = false` (D64).

## License

Apache-2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE) for third-party attribution.
