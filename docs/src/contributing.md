# Contributing to DaemonEye

## Where the rules live

Read these before writing code:

- [AGENTS.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/AGENTS.md): rules for contributors and AI assistants.
- [CODING_STANDARDS.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/CODING_STANDARDS.md): defect classes that code must avoid.
- [REVIEW.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/REVIEW.md): review policy.
- [GOTCHAS.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md): known traps.

Planned work is tracked in [GitHub issues](https://github.com/EvilBit-Labs/DaemonEye/issues). Report bugs and request features with the issue templates. Report vulnerabilities as described in [SECURITY.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/SECURITY.md), not in a public issue.

## Setup

You need Git, GnuPG and [mise](https://mise.jdx.dev/). mise installs the Rust toolchain, `just`, `protoc` and the other tools pinned in `mise.toml`.

```bash
git clone https://github.com/EvilBit-Labs/DaemonEye.git
cd DaemonEye
mise install                      # `just setup` does the same once `just` is available
mise exec -- pre-commit install   # install the Git hook
just build
just test
```

`just` is on your `PATH` only if mise is activated in your shell; otherwise prefix commands with `mise exec --`.

Without push access, fork the repository and clone your fork.

## Daily commands

| Command         | What it does                                                                          |
| --------------- | ------------------------------------------------------------------------------------- |
| `just build`    | build the workspace                                                                   |
| `just test`     | run tests (see [Testing](testing.md) for how CI differs)                              |
| `just fmt`      | format Rust code                                                                      |
| `just format`   | format Rust, Markdown and the justfile                                                |
| `just lint`     | format check, clippy, rustdoc, GitHub Actions and justfile lint                       |
| `just check`    | all pre-commit hooks, `lint`, and a test compile                                      |
| `just ci-check` | `check` plus tests, release build, security scan, coverage floor and GoReleaser check |
| `just bench`    | run benchmarks                                                                        |
| `just --list`   | list every recipe                                                                     |

Run `just ci-check` before opening a pull request. To build this book, install `mdbook-yml-header`, which `mise.toml` does not pin, then run `mise exec -- mdbook build docs`.

## Pre-commit hooks

The hooks in [`.pre-commit-config.yaml`](https://github.com/EvilBit-Labs/DaemonEye/blob/main/.pre-commit-config.yaml) run on each commit:

- File checks: size, case and Windows filename conflicts, merge markers, JSON, TOML, YAML and XML syntax, line endings, VCS permalinks.
- Rust: `fmt`, `clippy`, `cargo check`, build.
- Manifests: `cargo-sort`, `cargo-machete`, `cargo-audit`.
- `actionlint` for workflows, `shellcheck` for shell scripts, `mdformat` for Markdown.

Some hooks rewrite files and abort the commit; stage the result and commit again ([GOTCHAS.md §1.3](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md#13-pre-commit-hooks-rewrite-files-and-abort-the-commit)). Export `PROTOC` and run `git commit` directly, not under `mise exec` ([GOTCHAS.md §1.5](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md#15-run-git-commit-directly-with-protoc-exported-never-under-mise-exec)).

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org/) with a scope, as described in [the commit message style](https://github.com/EvilBit-Labs/DaemonEye/blob/main/.github/commit-instructions.md):

```text
fix(alerting): keep the delivery row when a sink times out
```

Sign off every commit for the [Developer Certificate of Origin](https://developercertificate.org/) and sign it with GPG:

```bash
git commit -s -S
```

`-s` adds the `Signed-off-by` line from your Git configuration. The `DCO` check must pass before a merge.

### Commit Signing and GPG Setup

1. Install GnuPG: `brew install gnupg pinentry-mac` on macOS, your package manager on Linux, or [Gpg4win](https://www.gpg4win.org/) on Windows.

2. Generate a key with `gpg --full-generate-key`. Use the same email as `git config user.email`.

3. Find the key ID, the part after the algorithm on the `sec` line:

   ```bash
   gpg --list-secret-keys --keyid-format=long
   ```

4. Add the public key to GitHub under Settings, SSH and GPG keys:

   ```bash
   gpg --armor --export <KEY_ID>
   ```

5. Configure Git to sign by default:

   ```bash
   git config --global user.signingkey <KEY_ID>
   git config --global commit.gpgsign true
   git config --global tag.gpgsign true
   ```

6. On macOS, add `pinentry-program /opt/homebrew/bin/pinentry-mac` to `~/.gnupg/gpg-agent.conf`, then run `gpgconf --kill gpg-agent`.

If signing fails:

- `No secret key`: the key ID in `git config user.signingkey` does not match `gpg --list-secret-keys`.
- `Inappropriate ioctl for device`: configure a `pinentry` program and restart `gpg-agent`, or run `export GPG_TTY=$(tty)`.

## Pull requests

1. Create a feature branch from `main`. Do not commit to `main`.
2. Make the change, with tests and documentation updates.
3. Open a pull request with a Conventional Commit title; a merge check enforces it. Disclose any AI tools used, as required by the [AI usage policy](https://github.com/EvilBit-Labs/DaemonEye/blob/main/AI_POLICY.md).
4. CI must pass: `quality`, `test`, the three `test-cross-platform` jobs, `coverage` and `DCO`. The branch can be at most 3 commits behind `main`.
5. The maintainer reviews the change. CodeRabbit is the primary review tool.
6. A human maintainer merges through the Mergify queue (`/queue`), which squashes. AI assistants never merge ([GOTCHAS.md §3.3](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md#33-merges-go-through-mergify-by-a-human)).

Contributions are licensed under [Apache 2.0](https://github.com/EvilBit-Labs/DaemonEye/blob/main/LICENSE).

## Contribution checklists

### Adding a detection rule

Files: `daemoneye-lib/src/detection/`, `daemoneye-lib/src/models/rule.rs`, `daemoneye-agent/src/detection_cycle.rs`, `daemoneye-lib/tests/detection_*.rs`, `daemoneye-agent/tests/detection_cycle_integration.rs`.

There is no supported way for an operator to load rules yet (#91).

- [ ] Define the rule with its SQL and metadata.
- [ ] Confirm it passes load-time validation (`detection/sql_validation.rs`).
- [ ] Add unit tests.
- [ ] Add an agent integration test, including alert delivery.
- [ ] Benchmark it if it is expensive.
- [ ] Write rustdoc for new public items.
- [ ] Run `just lint`.

### Adding a CLI option

Files: `daemoneye-cli/src/main.rs`, `daemoneye-lib/src/config.rs`, `daemoneye-cli/tests/cli.rs`.

The CLI is to reach the agent over IPC only ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md)), so add no new database access to it.

- [ ] Update the clap derive structures.
- [ ] Add configuration handling in `daemoneye-lib`.
- [ ] Write help text and set defaults.
- [ ] Add insta snapshot tests, covering short and long forms.
- [ ] Check the output with `NO_COLOR=1 TERM=dumb`.
- [ ] Write rustdoc for new public items.

### Optimizing the database write path

Files: `daemoneye-lib/src/storage/` (including `ingest/`), `daemoneye-lib/benches/database_operations.rs`.

- [ ] Record a criterion baseline first.
- [ ] Implement the change, batching where it applies.
- [ ] Confirm more than 1,000 records per second.
- [ ] Test with more than 10,000 processes.
- [ ] Profile memory.
- [ ] Keep the ACID guarantees.
- [ ] Document the performance characteristics.
