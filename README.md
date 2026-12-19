# Foli

A personal, local-first reference manager for Linux. Milestone 1 of [PLAN.md](PLAN.md) includes the
core library, the command-line interface and BibTeX/BibLaTeX export. Everything works offline. The
interactive interface, attachments, identifier lookup and bibliography import are not built yet.

## Build and test

Foli needs stable Rust 1.89 or later and a C compiler for the bundled SQLite.

```sh
cargo build --release --locked
cargo test --locked
cargo test --locked --test tex -- --ignored   # needs pdflatex, bibtex, biber and biblatex
```

The tests use temporary libraries. To try the release binary in a fresh library, run the
following in a separate shell from the project directory. Exiting the shell restores your
usual environment.

```sh
export PATH="$PWD/target/release:$PATH"
export HOME="$(mktemp -d)"
unset XDG_CONFIG_HOME XDG_DATA_HOME
foli --help
```

## Use

```sh
printf '%s' '{"type": "book", "title": "Categories for the Working Mathematician",
  "contributors": [{"given": "Saunders", "family": "Mac Lane"}], "year": 1971}' |
  foli add --stdin

foli search 'author:"mac lane" year:1970..1980' --sort year
foli show maclaneCategoriesWorkingMathematician1971 --json
foli cite maclaneCategoriesWorkingMathematician1971
printf '%s' '{"key": "cwm"}' | foli update maclaneCategoriesWorkingMathematician1971 --stdin
foli export --id cwm --format bibtex --output -
foli trash cwm
foli restore cwm
```

`foli --help` documents the JSON envelope and exit codes. `foli add --help` lists the input fields,
and `foli search --help` shows the query syntax. `samples/items.json` has more example records.

For automation, pass `--json` to receive an object with `schema_version`, `data`, `warnings`
and `error`. Use `data.id` to select a record and `--if-revision` with the last observed
`data.revision` when updating it. A stale revision produces exit code 4. Preview changes
with `--dry-run`, which uses an in-memory copy of the library.

## Behavior worth knowing

- **Global bibliography.** Each change rewrites `~/Library.bib`. Foli refuses to replace a file there
  that it did not generate. The change is still saved and the exit code is 5. Move the file, configure
  another path, or run `foli export --auto --force` to replace it.
- **Citation keys.** Keys never change on their own. Renaming or merging keeps old keys as aliases,
  which BibLaTeX documents can still cite. Classic BibTeX has no aliases, so Foli warns instead.
- **Math and capitalization.** Fields hold plain Unicode, so `$` and `{` are escaped on export. Use a
  field override such as `{"overrides": {"title": "On {HoTT} and $\\infty$-groupoids"}}`. If the
  field changes later, exports pause until you set the override again or remove it with `null`.
- **Merging.** Preview conflicts with `foli merge TARGET SOURCE --dry-run`. To keep the target's values when fields conflict, pass `--keep-target`. The
  absorbed record is kept in the database, but there is no command to undo a merge.

## Configuration

`~/.config/foli/config.toml` is optional. Foli uses these defaults when the file is absent.

```toml
lock_timeout_ms = 5000

[citekeys]
formula = "auth.lower + shorttitle(3,3) + year"

[[exports]]
scope = "all"
format = "biblatex"        # or "bibtex"
path = "~/Library.bib"
automatic = true
```

Formulas support `auth`, `year`, `shorttitle(n,m)`, quoted text, `+`, `||`, parentheses, `.lower` and
`.upper`. Setting `exports = []` at the top level before any section turns automatic export off. The library itself is
`~/.local/share/foli/library.sqlite3`.
