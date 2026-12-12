# Harnix

Harnix is a cross-platform, plugin-based, AI-native remote development environment: a headless Rust IDE Server (`harnixd`) with thin desktop and mobile clients. See [docs/requirements.md](docs/requirements.md) (index page) for the split specification: `docs/requirements/`, `docs/design/`, `docs/decisions.md`, `docs/history.md` (content since v0.32, restructured 2026-12-12).

## Status

Local initialization (spec decision D68): **no GitHub organization or remote repository exists yet**. The target remote is `harnix-ide/harnix` (organization and repository to be created; see [section 6.2](docs/design/security-and-ops.md) of the specification). Until then this directory is the sole source of truth — do not reference any `lodestar-ide` address.

This workspace currently contains the first crate only:

```text
Cargo.toml                  workspace (resolver 3, edition 2024, unsafe_code = forbid)
rust-toolchain.toml         Rust 1.100.1 pinned + rustfmt / clippy
crates/harnix-core/         document model primitives: byte offset <-> (line, UTF-16 column) mapping
docs/requirements.md        index page (see it first)
docs/decisions.md           D01-D68 decisions
docs/history.md             history records
docs/requirements/          requirements by module
docs/design/                technical design by module
.github/workflows/ci.yml    fmt / clippy / test jobs (required status checks once a remote exists)
LICENSE                     Apache-2.0
NOTICE                      third-party attribution (none bundled yet)
vendor/licenses/            verbatim license texts of bundled third parties
CONTRIBUTING.md             DCO sign-off and local verification commands
```

All crates declare `publish = false`: V1 publishes nothing to crates.io (D64).

## Development

The toolchain is pinned to Rust 1.100.1 (see rust-toolchain.toml; workspace rust-version is 1.100). The three commands below mirror CI exactly (spec [section 6.2](docs/design/security-and-ops.md) / FR-A15):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

Contributions require DCO sign-off (`git commit -s`); see [CONTRIBUTING.md](CONTRIBUTING.md).

## Identifiers

| Thing | Value |
| --- | --- |
| Product | Harnix |
| Desktop / mobile client binaries | harnix / harnix-mobile |
| Headless server binary | harnixd |
| Project config directory | .harnix/ |
| Crate prefix | harnix- (root crate: harnix-core) |
| GitHub organization / repository | harnix-ide / harnix-ide/harnix (**to be created**, D68) |
| crates.io account | login `osenberg-x` (display name change to `harnix` pending; see spec 1.5.2) |

`lodestar` / `lodestar-core` are historical names (spec D48-D58 and changelog). They are not current identifiers, and no repository exists under them.