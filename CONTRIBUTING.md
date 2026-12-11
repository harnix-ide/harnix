# Contributing

Harnix is developed locally first; there is no public remote repository
yet (spec section 6.2). Until `harnix-ide/harnix` is created,
contributions are by invitation of the repository owner.

## Developer Certificate of Origin (DCO)

Every commit must carry a Developer Certificate of Origin sign-off:

```sh
git commit -s -m "Your change"
```

The `-s` flag appends a `Signed-off-by: Your Name <you@example.com>`
trailer, certifying the DCO (<https://developercertificate.org/>).
Commits without the sign-off will not be accepted once a remote exists.

## Local verification

The following three commands mirror CI exactly (spec FR-A15) and must
all pass before a commit is made:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-features
```

All workspace crates declare `publish = false` (V1 publishes nothing
to crates.io, spec D64). Do not remove that declaration.
