# Development Gotchas & Pitfalls

This document tracks non-obvious behaviors and hard-won lessons in the DaemonEye codebase to assist future maintainers and contributors.

**The bar:** a gotcha is a *specific lesson learned the hard way* — a surprise that cost real time. Prescriptive "how we do X" rules (standards, architecture, requirements) belong in [AGENTS.md](AGENTS.md), **not** here. Add an entry whenever a surprise costs more than a few minutes; keep standards out so this stays a list of traps, not a second style guide.

## 1. Testing, Linting & CI

### 1.1 Local `cargo test` Does Not Match CI

CI runs `cargo nextest run --profile ci --all-features` on a Linux / macOS / Windows matrix. A local `cargo test --workspace` (one OS, default features) is **not** equivalent and routinely passes while CI fails.

- **Misses feature-gated code:** anything behind a non-default feature (e.g. `fuzzy-hashes`) only compiles/runs under `--all-features`.
- **Misses platform `cfg` code:** `#[cfg(windows)]` / `#[cfg(unix)]`-only paths only compile on that platform. The most common bite is a `use` that is referenced *only* inside a `#[cfg(unix)]` block — fine on Linux/macOS, but on Windows it's an unused import, and the workspace `warnings = "deny"` turns that into a build failure.
- **You can't cross-compile to Windows locally:** the macOS dev host can't build the `x86_64-pc-windows-msvc` target — `blake3`'s build script needs the MSVC assembler (`ml64.exe`). So Windows-only `cfg` issues validate **only** in CI.
- **Mitigation:** gate `cfg`-specific imports with the *same* `cfg` as their use (`#[cfg(unix)] use ...;`). Before declaring a feature-gated change done, run `cargo clippy --workspace --all-targets --all-features -- -D warnings` locally; accept that Windows-`cfg` correctness ultimately rides on CI.
- **`figment::Jail` paths must be joined, not formatted:** on Windows `jail.directory()` is a verbatim `\\?\` path, where `/` is not a separator, so `format!("{dir}/{name}")` names one non-existent component and the test fails on the Windows leg only (with the other legs `cancelled` by fail-fast, not failed). Use `jail.directory().join(name)`. Write-up: [`docs/solutions/build-errors/figment-jail-paths-must-be-joined-on-windows.md`](docs/solutions/build-errors/figment-jail-paths-must-be-joined-on-windows.md).

### 1.2 `clippy::expect_used` Is Denied in Production Code

The workspace denies `clippy::expect_used`, `unwrap_used`, and `panic` outside tests. `.expect("...")` will fail `clippy -- -D warnings` in any non-test path.

- **Why it's denied (not just style):** in a privilege-separated daemon a panic is a DoS-class failure — `expect()`/`unwrap()` terminate the process immediately, breaking availability and cutting off observability at the worst moment. Security-critical paths must degrade, not abort.
- **Use instead:** `?`, `unwrap_or_default()`, `unwrap_or_else(...)`, or explicit error handling.
- **Tests are exempt:** every `#[cfg(test)]` module carries a `#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` header by convention. Keep it on new test modules — don't remove it, and don't "fix" it. A reviewer suggestion to strip the module-wide allow is declining the project's own test convention.

### 1.3 Pre-commit Hooks Rewrite Files and Abort the Commit

`pre-commit` runs `cargo fmt` and `mdformat` (markdown), both of which **modify files in place**. When they change a staged file, the commit aborts:

- `cargo fmt` → "Stashed changes conflicted" if unstaged changes coexist.
- `mdformat` → "files were modified by this hook".
- **Fix:** let the hook reformat, then `git add` the reformatted files and commit again. Run `cargo fmt --all` and reset unrelated unstaged files before staging to avoid the stash conflict.

### 1.4 Cross-Crate Trait Methods Need the Trait in Scope

To call a trait method on a type from another crate, the trait must be imported even if you never name it directly — e.g. `use daemoneye_eventbus::rpc::RegistrationProvider;`. Without it the method "doesn't exist" with a confusing error. Common in tests exercising cross-crate behavior.

### 1.5 Run `git commit` Directly With `PROTOC` Exported, Never Under `mise exec`

The pre-commit hooks build the workspace and run `cargo-audit`, so a commit needs `PROTOC` in the environment: `export PROTOC="$(mise which protoc)"`, then plain `git commit`. Do not run it as `mise exec -- git commit`: the `cargo-audit` pre-commit hook fails against git's temporary index when git runs under `mise exec`. The hook itself runs `cargo audit` with `GIT_INDEX_FILE` unset: the advisory-db fetch writes that database's entries into the index the variable names, and the commit then dies with `invalid object ... for '.github/actions/install-rustsec-admin/action.yml'` and `Error building trees`.

### 1.6 A Lockfile Change and Its Manifest Change Go in the Same Commit

A path-limited commit that leaves a `Cargo.toml` change out while including `Cargo.lock` gets its lockfile rewritten by the clippy hook: pre-commit stashes the manifest change that is not in the commit, cargo then re-resolves the lockfile without it, and the commit aborts with "files were modified by this hook". Commit a dependency edit and the `Cargo.lock` change it causes together.

## 2. Toolchain (mise)

### 2.1 mise pipx Tools Need `uv` Installed

`mise.toml` sets `[settings.pipx] uvx = true`, but if the `uv` tool itself is missing from `[tools]`, mise's pipx flow falls back to plain `pip` for some steps and passes `uv`-only flags (e.g. `--uploaded-prior-to=<lockfile-timestamp>`) that `pip` rejects (`no such option: --uploaded-prior-to`). Every CI job then dies at the "Set up mise toolchain" step.

- **Fix:** keep `uv = "latest"` in `[tools]`.
- **This is NOT a Python-version problem** (3.14 works locally). Full write-up + the misdiagnosis trail: [`docs/solutions/build-errors/mise-pipx-uploaded-prior-to-pip-uvx-fix.md`](docs/solutions/build-errors/mise-pipx-uploaded-prior-to-pip-uvx-fix.md).

### 2.2 A pipx Tool Keeps Its Old Interpreter After the Python Pin Moves

A `pipx:`/`uvx:` tool is installed once into its own venv, and that venv hard-codes the interpreter present at install time. Bumping `python` in `mise.toml` does not migrate it, so the tool keeps running on the old version indefinitely and fails only when it needs a newer feature — with a message that reads like a config error. `just format-docs` failed with `'exclude' patterns are only available on Python 3.13+` while `python3 --version` reported 3.14.7, because mdformat's venv was built on 3.11.15.

- **Unlike §2.1, this one *is* a Python-version problem** — just not the one on `PATH`. Read `head -1` of the tool's shim to find the interpreter it actually uses.
- **Fix:** `mise uninstall "pipx:<tool>@<ver>"` then `mise install "pipx:<tool>@<ver>"`. Do this for every `pipx:` entry whenever the `python` pin changes.
- Full write-up: [`docs/solutions/build-errors/mise-pipx-venv-stale-after-python-pin-change.md`](docs/solutions/build-errors/mise-pipx-venv-stale-after-python-pin-change.md).

## 3. CI Infrastructure & Bots

### 3.1 Benchmarks Don't Run on PRs

`.github/workflows/benchmarks.yml` is `workflow_dispatch`-only — shared GitHub runners are too inconsistent for latency/throughput benchmarking to gate on. Don't expect benchmark results in PR CI; run them locally or via manual dispatch.

### 3.2 Dosubot Pushes to Open PRs

Dosubot auto-pushes a documentation commit when a PR opens, which cancels and restarts any in-progress CI run. This is normal — the cancelled run isn't a real failure, the re-triggered run is what counts. If your local branch diverges, `git pull --rebase` over the Dosu commit before pushing.

### 3.3 Merges Go Through Mergify, By a Human

Per AGENTS.md rule 01, merges are performed by a human maintainer via Mergify (the merge queue / `/queue` command), never by an AI assistant. `.mergify.yml` uses the current schema (`queue_rules` + `merge_protections` + `merge_protections_settings`); bot PRs auto-merge via `auto_merge_conditions`, maintainer PRs are enqueued manually. Allowed merge methods are **squash** and **rebase** (no merge commits).

### 3.4 Security Scanners Flag Non-Obvious Things

- **zizmor** (GitHub Actions): every workflow needs an explicit top-level `permissions:` block, or it flags the implicit broad token. Add `permissions: { contents: read }` (or narrower) to each workflow.
- **CodeQL `rust/cleartext-logging`**: don't interpolate sensitive values into `assert!`/`assert_eq!` messages — CodeQL treats assert-message interpolation as logging and flags it as cleartext logging of sensitive data.

## 4. Code & Domain

### 4.1 Unix Socket Path Limit Is 107 Bytes

`sockaddr_un.sun_path` is 108 bytes including the trailing NUL — the usable limit is **107**, not 255. Validate socket paths against 107. That is Linux: on macOS `sun_path` is 104 bytes, so the limit is 103, and the check in `daemoneye-lib/src/config.rs` does not yet account for it ([#437](https://github.com/EvilBit-Labs/DaemonEye/issues/437)).

### 4.2 ssdeep Stays Off the Cryptographic Hasher

ssdeep / CTPH is a non-cryptographic binary-change signal — **never** add it as a `HashAlgorithm` variant in `MultiAlgorithmHasher`. `HashResult.hashes` enforces a cryptographic-only invariant (`is_cryptographically_secure`, 64-hex-char length). ssdeep lives on its own path (`daemoneye-lib/src/integrity/fuzzy.rs`) and is carried as a dedicated field, not as an identity hash.

### 4.3 redb Defaults to a 1 GiB Page Cache, and macOS RSS Overstates What It Holds

`EventStore` used to open redb with `Database::create`, which sets a **1 GiB** read cache. Resident memory then tracked the bytes a scan touched (358 MiB at 168 buckets, 207 MiB at 84) and no `DetectionConfig` knob reached it. It is now `database.page_cache_mb`.

- **RSS is the wrong peak on macOS.** `malloc` marks freed pages reusable and leaves them resident. `footprint -p <pid>` reports them as "Reclaimable" and excludes them from its `Footprint:` total. Runs at a 4 MiB cache showed 200-290 MiB of RSS over a ~50 MiB footprint, bimodally, with `Malloc Small` reclaimable at 138-218 MiB. Set `DETECTION_MEMORY_FOOTPRINT=1` for the live number, but note the sampler perturbs the RSS peak, so use it as a diagnostic, not the record.
- Full write-up and the part still unexplained: [`docs/decisions/2026-10-08-t6-full-retention-memory.md`](docs/decisions/2026-10-08-t6-full-retention-memory.md).

## 5. Clippy & Rustdoc Lint Traps

`cargo clippy -- -D warnings` runs with pedantic/nursery/restriction lints enabled; these specific traps fail the build in non-obvious ways (never silence with `#[allow]` unless justified — `08. Never remove clippy restrictions`):

- **`uninlined_format_args`**: use inlined `{variable}` in `format!`/`anyhow!`, not positional `{}` + trailing args.
- **`unnecessary_negation`**: put `==` checks first in if/else, not `!=` then `else`.
- **`map_err_ignore`**: name ignored closure vars (`|_elapsed|`, not `|_|`).
- **`as_conversions`**: intentional casts need `#[allow(clippy::as_conversions)]` with a `// SAFETY:` comment.
- **`future_not_send`**: never `.await` inside `info!`/`debug!`/`warn!`/`error!` — extract the value into a binding first, then log it.
- **`string_slice`**: denied — use `split_once('=')` / `char_indices()`, never `&s[..pos]`, on untrusted input.
- **`items_after_statements`**: all `const` declarations go at the top of the function, not after a `return`.
- **`redundant_pub_crate`** (nursery): for sibling-only visibility across submodules, use `pub(super)`, not `pub(crate)`.
- **Rustdoc broken links**: escape brackets in paths (`/proc/\[pid\]/stat`) to avoid broken-link warnings.
