<p align="center">
  <img src="crates/harnix-desktop/assets/harnix-icon.png" width="96" alt="Harnix">
</p>

# Harnix

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml/badge.svg)](https://github.com/harnix-ide/harnix/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

Harnix is a cross-platform, AI-native remote development environment written in Rust. It is split in two: a headless server (`harnixd`) that owns the workspace — editing, language servers, Git, terminal, search, and the agent runtime — and a thin desktop client (`harnix`, built on the `rune` UI toolkit) that only renders and takes input. The same server runs next to the client locally, or on a remote machine behind a single system `ssh` tunnel.

> Status: development stands at milestone M4b-2e (see [Status](#status)). This is a pre-1.0 codebase under active development, not a finished product.

## Features

- **Editor and workspace** — a document model with byte-offset to line/UTF-16-column mapping, Tree-sitter syntax highlighting, GFM Markdown preview, file tree, command palette, keymap, and a three-level configuration system (user / project / workspace). Opening a single file uses a lightweight mode that starts no server.
- **Development tools on the server** — per-workspace isolated LSP (Rust and Go first, TypeScript/JavaScript and Python second, gated by the D65 trust model), Git status/diff/conflict handling, persistent PTY terminals, and full-text search backed by ripgrep.
- **Remote development** — one system `ssh` tunnel carries workspace commands, terminal traffic, file transfers and port forwarding. Hosts without `harnixd` can use standalone SFTP. `harnixd` is launched or attached automatically on the remote side; reconnecting keeps your terminals alive.
- **Agent, with approval in the loop** — a single-agent advisor/execute mode over OpenAI-compatible and native Anthropic endpoints. Commands run in an OS sandbox behind six permission layers and a read-only package-cache proxy; changes wait in a pending-patch queue until you approve them (HMAC-signed), every step lands in a tamper-evident encrypted audit log, and automatic shadow snapshots (external `GIT_DIR`) allow one-click rollback.
- **Agent tooling** — MCP tool hosting, `@file` mentions and `/` commands in the composer, long-session compaction with search/rewind/fork, per-role model routing with fallbacks and budgets, and highlighted diff review with a sandbox grant-upgrade loop.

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

Still pending: M4b-3 (web/PWA mobile client, signed in-app updater, local Ollama tuning) is deferred and picked up on demand. macOS is the primary development platform. CI runs workspace checks on Linux. The packaging workflow checks the macOS and Windows builds. Full device testing on Windows and Linux is still pending.

## Naming

Harnix uses `harnix` for the client, `harnixd` for the server and `.harnix/` for project configuration. Keep workspace trust settings in `.harnix/workspace.toml` local to your machine. The [repository](https://github.com/harnix-ide/harnix) uses the `harnix-*` crate prefix. All crates set `publish = false` (D64).

## License

Apache-2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE) for third-party attribution.
