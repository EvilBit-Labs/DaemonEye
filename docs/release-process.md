# Release Process

No release has been published. The workflow and GoReleaser configurations below are in the repository but have never run for a release tag.

## What a tag does

Pushing a tag that matches `v*.*.*` starts [`.github/workflows/release.yml`](../.github/workflows/release.yml). It runs one job per operating system, each calling `goreleaser release --clean` with its own configuration:

| Job     | Configuration              | Targets                                                 |
| ------- | -------------------------- | ------------------------------------------------------- |
| Linux   | `.goreleaser-linux.yaml`   | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` |
| macOS   | `.goreleaser-macos.yaml`   | `x86_64-apple-darwin`, `aarch64-apple-darwin`           |
| Windows | `.goreleaser-windows.yaml` | `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`     |

Each configuration builds `procmond`, `daemoneye-agent` and `daemoneye-cli` with `cargo build --release` and appends to the GitHub release for the tag. Archives and checksums are GoReleaser's defaults; the configurations do not customize them.

Check these on the first real release:

- All three jobs use the default checksum file name, so their uploads to one release may collide.
- The Linux job installs an `aarch64` cross compiler; that cross build has not been exercised by a release.

## Cutting a release

1. Confirm CI is green on `main`.

2. Set the version in the workspace `Cargo.toml`, rebuild so that `Cargo.lock` picks it up, and merge both files in one pull request. The release build runs `cargo fetch --locked`, which fails on a stale lockfile.

3. A maintainer creates and pushes a signed tag:

   ```bash
   git tag -s v0.1.0 -m "v0.1.0"
   git push origin v0.1.0
   ```

4. Check all three jobs and the assets on the GitHub release.

## Testing a configuration locally

Run the recipe for the operating system you are on. It builds a snapshot and publishes nothing:

```bash
just goreleaser-test-macos    # or goreleaser-test-linux, goreleaser-test-windows
mise exec -- goreleaser check --config .goreleaser-macos.yaml
```

The configurations have a `before` hook that runs `rustup default stable`, which changes your default Rust toolchain.

The `goreleaser-check`, `goreleaser-build` and `goreleaser-snapshot` recipes pass no `--config`, and there is no default GoReleaser file in the repository, so they do not test the release configurations.

## Not wired up

These are planned or intended, with no tracking issue for the release pipeline:

- Artifact signing and build provenance attestations. The workflow requests the `attestations` permission but has no attestation step.
- Homebrew or other package publishing. The macOS job receives a tap token that no configuration uses.
- A changelog file.
- Version bumping with `cargo release`. The `just release*` recipes exist, but `.cargo-release.toml` names a package that is not in the workspace.

Service installation and deployment files are [#422](https://github.com/EvilBit-Labs/DaemonEye/issues/422) and [#423](https://github.com/EvilBit-Labs/DaemonEye/issues/423).
