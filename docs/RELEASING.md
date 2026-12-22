# Releasing

The version lives in `Cargo.toml`; changes are listed in [docs/CHANGELOG.md](CHANGELOG.md).

1. Bump `version` in `Cargo.toml` and run `cargo build` to update `Cargo.lock`.
2. In `docs/CHANGELOG.md`, rename "Unreleased" to the new version and date, and add a new empty "Unreleased".
3. Commit, then `git tag -a vX.Y.Z -m vX.Y.Z` and `git push origin main vX.Y.Z`.
