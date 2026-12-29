# DaemonEye Documentation

This directory is the source of truth for DaemonEye's design. Work is tracked in [GitHub issues](https://github.com/EvilBit-Labs/DaemonEye/issues), under [epic #64](https://github.com/EvilBit-Labs/DaemonEye/issues/64), not in documents.

## Layout

| Path           | Contents                                                           |
| -------------- | ------------------------------------------------------------------ |
| `src/`         | The book and the design. `src/SUMMARY.md` is its table of contents |
| `adr/`         | Architecture decision records; see [the index](./adr/README.md)    |
| `decisions/`   | Dated records of measurements and decisions                        |
| `solutions/`   | Dated records of solved problems                                   |
| `explainers/`  | Dated explanations of single concepts                              |
| `archive/`     | Dated, superseded material                                         |
| `plans/`       | Local working plans, not tracked in git                            |
| `brainstorms/` | Local working notes, not tracked in git                            |

Dated records describe the project when they were written and are not kept current. Pages in `src/` are kept current and say for each feature whether it is built or planned.

## Building the book

```bash
mise install                    # mdbook and most preprocessors
mise exec -- cargo install mdbook-yml-header  # not in mise.toml
mise exec -- mdbook build docs  # output in docs/book/
mise exec -- mdbook serve docs  # local preview
```

The [Deploy Documentation workflow](../.github/workflows/docs.yml) builds the book with the Rust API docs under `api/`, and publishes to GitHub Pages from `main`.

`book.toml` sets `create-missing = true`, so a build creates an empty file for any `SUMMARY.md` entry whose page does not exist.

## Adding a page

1. Add the file under `src/`.
2. Add it to `src/SUMMARY.md`.
3. Use Mermaid for diagrams and relative links between pages.

See the [Contributing guide](./src/contributing.md) for the rest of the contribution process.
