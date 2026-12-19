# Foli

A personal, local-first reference manager for Linux. Milestones 1 and 2 of [PLAN.md](PLAN.md) cover
the core library, an interactive terminal interface, a command-line interface, attachments and
BibTeX/BibLaTeX export. Everything works offline. Identifier lookup and bibliography import are not
built yet.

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
unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME
foli
```

## Interactive interface

Run `foli` in a terminal of at least 40×10 characters. A size of 80×24 or more is comfortable. The bottom line
shows the main keys and `?` lists all of them.

| Key | Action |
| --- | --- |
| `j` / `k`, `gg` / `G`, `Ctrl-D` / `Ctrl-U` | Move by row, to the ends, by page |
| `/` | Search as you type. `Enter` keeps the search and `Esc` cancels it |
| `s` / `S` | Sort by the next column / reverse the order |
| `a` / `e` | Add / edit a reference |
| `f` / `F` | Attach a file / list, open and manage files |
| `Enter` | Open the primary file |
| `y` / `Y` | Copy the citation key / choose what to copy |
| `x` | Preview the bibliography entry, then copy it or write it to a file |
| `v` / `Space` | Select a range / select one reference. `y`, `Y` and `x` use the selection |
| `Tab` | Show or hide details |
| `Esc` | Clear the selection, then the search |
| `:` | Commands such as `:sort year desc`, `:attach ~/paper.pdf` and `:export bibtex` |
| `?` / `q` | Help / quit |

To add your first reference, press `a`, type a title, move with `Tab`, and save with `Ctrl-S`. The citation key
is previewed as you type. Press `f`, enter a path (`Tab` completes it), check the proposed
destination and press `Enter`. `Enter` opens the file and `y` copies the key.

Foli remembers the sort order, details panel and column preferences. Use `:width key 24` to
reserve 24 characters for citation keys or `:width authors hide` to hide authors. Either column
accepts `auto` to restore automatic sizing. The title fills the remaining space.

In the editor, write names as `Family, Given`, `Family, Given, Jr.` or `{Organization}`, separated by
`;`. A hint shows how the names are read. Relations, LaTeX overrides of fields other than the title
and less common `extra` data can only be changed with `foli update`.

Changes made by the CLI or another window appear within about half a second. If a reference changes
while you are editing it, your text stays and saving asks whether to combine both versions. Fields
that changed on both sides are marked with `!`.

## Command line

```sh
printf '%s' '{"type": "book", "title": "Categories for the Working Mathematician",
  "contributors": [{"given": "Saunders", "family": "Mac Lane"}], "year": 1971}' |
  foli add --stdin

foli search 'author:"mac lane" year:1970..1980' --sort year
foli show maclaneCategoriesWorkingMathematician1971 --json
foli cite maclaneCategoriesWorkingMathematician1971
printf '%s' '{"key": "cwm"}' | foli update maclaneCategoriesWorkingMathematician1971 --stdin
foli export --id cwm --format bibtex --output -
foli attach cwm "./my scan.pdf"
foli attach cwm ./errata.pdf --label Errata
foli open cwm
foli attachment list cwm
foli attachment relink cwm 2 ~/Library/"moved errata.pdf"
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
- **Attachments.** A file from elsewhere is copied into `~/Library` under a name such as
  `Displayed Categories - Ahrens and Lumsdaine (2019).pdf`. A file already in that folder is linked in
  place and keeps its name. Foli never overwrites or deletes attached files, and detaching leaves the
  file on disk. Annotating a file is fine. After moving the folder, change `directory` below. After
  moving a single file, relink it with `l` in the files list or `foli attachment relink`.
- **File names.** Editing a reference does not rename its files. `r` in the files list or
  `foli attachment rename` does so for copies made by Foli.
- **Upgrades.** Before upgrading the database, Foli saves a verified copy in
  `~/.local/share/foli/backups/`.
- **Merging.** Files of both records are kept. Preview conflicts with `foli merge TARGET SOURCE --dry-run`. To keep the target's values when fields conflict, pass `--keep-target`. The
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

[attachments]
directory = "~/Library"
filename = "{title} - {authors} ({year})"   # also {key}

[clipboard]
citation = "\\cite{{keys}}"                 # {keys} is replaced by key1,key2
```

Files open with `xdg-open`, and copying uses `wl-copy`, `xclip` or `xsel`, whichever is available.
To use other programs, name one or list it with its arguments. The path replaces `{path}` or goes
last. The clipboard command receives the text on standard input. Viewers must open their own window.
If you already have a `[clipboard]` section, add `command` there.

```toml
[viewers]
pdf = "zathura"
default = ["xdg-open", "{path}"]

[clipboard]
command = ["xclip", "-selection", "clipboard"]
```

Change keys in `~/.config/foli/keybindings.toml`. A listed action gets exactly the given keys, and an
empty list disables it. Press `?` to see every action. The names are `down`, `up`, `page_down`,
`page_up`, `first`, `last`, `search`, `sort`, `reverse`, `details`, `add`, `edit`, `attach`, `files`,
`open`, `copy_key`, `copy_menu`, `export`, `visual`, `toggle`, `clear`, `refresh`, `command`, `help`
and `quit`. Keys inside the editor and dialogs are fixed.

```toml
[normal]
down = ["j", "ctrl-n"]
first = ["g g"]
copy_key = ["y", "f5"]
```

Formulas support `auth`, `year`, `shorttitle(n,m)`, quoted text, `+`, `||`, parentheses, `.lower` and
`.upper`. Setting `exports = []` at the top level before any section turns automatic export off. The library itself is
`~/.local/share/foli/library.sqlite3`.
