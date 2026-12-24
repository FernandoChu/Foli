# Foli

Foli is a personal reference manager for Linux with an interactive terminal interface and a CLI.
Look up records by DOI, arXiv ID, ISBN or PMID, organize collections and attachments, and maintain a
BibLaTeX or BibTeX file. Identifier lookup, metadata refresh and PDF retrieval need a network connection.
See [PDF downloads](#pdf-downloads) for provider settings.

## Run with Nix

With flakes enabled on Linux, run Foli directly or install it in your profile.

```sh
nix run github:FernandoChu/Foli
nix profile install github:FernandoChu/Foli
```

The default package includes Poppler, `xdg-open`, and clipboard tools for Wayland and X11.
It uses the same library and configuration as a Cargo build.

To use Foli in a NixOS or Home Manager flake, add this input alongside `nixpkgs`.

```nix
inputs.foli = {
  url = "github:FernandoChu/Foli";
  inputs.nixpkgs.follows = "nixpkgs";
};
```

In a Home Manager module that receives `inputs` and `pkgs`, add
`inputs.foli.packages.${pkgs.stdenv.hostPlatform.system}.default` to `home.packages`.
Run `nix flake update foli` in your configuration directory to pin a newer commit, then
rebuild your configuration.

From a checkout, `nix build` builds the package and runs its tests. Use `./result/bin/foli`
to run that build.

## Build and test

Foli needs stable Rust 1.89 or later and a C compiler for the bundled SQLite.
PDF downloads use Poppler’s `pdfinfo`. PDF indexing and DOI extraction use `pdftotext`.
Both commands are optional. Put them on your PATH to enable those features.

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
shows shortcuts for the current screen. Each bold cyan key precedes its action. A trailing `…`
means more shortcuts are available.

Press `?` in the library for help. It lists the keys of each mode and how to enter it. Modes are
named as in the bottom line, and the current one comes first. `Tab` switches to the commands and the search terms. Press `/` and
type to search all pages, for example `/pdf`. One letter shows what that key does in every mode.
`Enter` keeps the search and `Esc` clears it. `:help TEXT` searches directly.

| Key | Action |
| --- | --- |
| `j` / `k`, `gg` / `G`, `Ctrl-D` / `Ctrl-U` | Move by row, to the ends, by page |
| `/` | Search as you type. `Enter` keeps the search and `Esc` cancels it |
| `s` / `S` | Sort by the next column / reverse the order |
| `c` / `n` | Browse collections / edit Markdown notes |
| `a` / `e` | Add manually / edit a reference |
| `i` | Paste identifiers or bibliography entries for review |
| `R` / `r` | Fetch new metadata / reload the local library and key formula |
| `f` / `F` | List, open and manage files / attach a file |
| `f` then `b` | Download the PDF with the Foli browser extension |
| `Enter` | Open the primary file |
| `o` | Open the URL in your browser, or the DOI or arXiv page if there is none |
| `y` / `Y` | Copy the citation key / choose what to copy |
| `x` | Preview the bibliography entry, then copy it or write it to a file |
| `v` / `Space` | Select a range / select one reference. `y`, `Y` and `x` use the selection |
| `d` | Move the current reference or selection to trash, or restore it from trash |
| `T` | Switch between the library and trash |
| `D` | Permanently delete the current reference or selection, in the library or the trash |
| `u` | Review the last action available for undo |
| `Tab` | Show or hide details |
| `Esc` | Clear the selection, then the search |
| `:` | Commands such as `:sort year desc`, `:attach ~/paper.pdf` and `:export bibtex` |
| `?` / `q` | Help / quit |

To add your first reference, press `a`, type a title, move with `Tab`, and save with `Ctrl-S`. The citation key
is previewed as you type. Press `F`, enter a path (`Tab` completes it), check the proposed
destination and press `Enter`. `Enter` opens the file and `y` copies the key.

The library lists each reference's title, authors, year, file type and citation key.
Foli remembers the sort order, details panel and column preferences. Use `:width key 24` to
reserve 24 characters for citation keys or `:width authors hide` to hide authors. Either column
accepts `auto` to restore automatic sizing. The title gets the remaining space, up to 80 characters.
Details appear beside the list in terminals of at least 200 columns and below it in narrower ones.
They start with the type, such as `journal_article`. Search for `type:book` to list references of
one type.

Foli uses the [Catppuccin Mocha](https://catppuccin.com/palette) colors, made for dark backgrounds:
authors, dates, links and files each get their own color, and each mode its own badge. On a light
background, set `theme = "terminal"` at the top of `config.toml` to use your terminal's colors.
`r` applies a change.
The layout follows the terminal when you resize it. Set widths apply to every terminal size, so
prefer `auto` if you switch between displays.

When adding or editing a reference, click a label to focus its field or click in the text to place
the cursor. The mouse wheel moves through fields. Click the current type to cycle through types.
Click **Save** or **Cancel** at the top right, or press `Ctrl-S` or `Esc`. If you cancel with unsaved
changes, choose **Discard**, **Save** or **Back** beside the prompt.

In the library, click a reference to move the cursor to it, or use the mouse wheel to move through
the list. While the library or the editor is open, the terminal's own text selection usually needs
`Shift` held while dragging. Other screens leave the mouse to the terminal.

In the editor, write names as `Family, Given`, `Family, Given, Jr.` or `{Organization}`, separated by
`;`. A hint shows how the names are read. Use `:correction KEY` on the original work to
[link a published correction](#published-corrections). Other relations, LaTeX overrides of
fields other than the title and less common `extra` data can only be changed with `foli update`.

Changes made by the CLI or another window appear within about half a second. If a reference changes
while you are editing it, your text stays and saving asks whether to combine both versions. Fields
that changed on both sides are marked with `!`.

### Import and review

Press `i` or enter `:import`. Paste a DOI, arXiv ID, ISBN, PMID, a list of identifiers (one per line),
or a block of BibTeX or BibLaTeX. Press `Enter` to preview. Pasting a bibliography or identifiers
into the empty title of a new reference also opens this screen.

- Move with `j` and `k`. Use `Space` to include or exclude a new reference.
- Press `e` to edit a candidate, resolve a key conflict or fill in a failed lookup manually.
  Press `Ctrl-S` to return to the preview. Press `r` to retry the highlighted identifier.
- Exact matches keep their existing record. Possible matches by title, first author and year
  start unchecked. Select them explicitly to keep a separate reference.
- Press `Ctrl-S` in the review screen to save the checked entries or `Esc` to cancel.
  New imports with a DOI or arXiv ID start PDF downloads in the background. Use `:downloads` to check
  progress or `F` to attach a local file.

Press `R` on a reference to compare its metadata with the provider. Foli protects fields that
differ from the previous provider snapshot and fields with LaTeX overrides. For a manual or
bibliography record, the first refresh fills gaps. Press `Ctrl-S` to apply the changes.
If you edit a field and its LaTeX override becomes stale, choose `k` to keep the LaTeX,
`d` to discard stale overrides, or `Esc` to edit further.

### Citation key review

Run `:formula` to edit the formula with a live preview for the current reference or selection.
`Ctrl-U` clears text back to the start. `Ctrl-S` saves a valid formula for future additions.
Use `:regenerate` separately to preview renames. Check existing citations before confirming with `y` or `Enter`.
Foli retains the old keys as aliases. Press `Esc` to cancel either operation.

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

### Import and refresh from a script

```sh
foli add "ISBN 0-201-03801-3" --json
foli add PMID:26017442 --no-download --json
foli add 10.1038/nature14539 --json
foli add https://arxiv.org/abs/1706.03762 --json
printf '%s\n' '1706.03762' '10.1038/nature14539' | foli import --format identifiers --stdin --json
foli import --format biblatex --stdin --dry-run --json < papers.bib
foli import --format biblatex --stdin --json < papers.bib
```

ISBN lookup uses Open Library. Both ISBN-10 and ISBN-13 work, including hyphens.
PubMed accepts URLs, `PMID:` prefixes and bare seven- or eight-digit numbers. Use a prefix
for shorter IDs. An ISBN can identify both a book and its chapters. An ISBN lookup matches
the book. A PubMed article may supply a DOI for PDF retrieval.

`import` accepts `auto` (default), `identifiers`, `bibtex` and `biblatex`. Both bibliography
options use the same offline parser. Identifier previews contact providers for new IDs.
An exact identifier repeat returns the existing item with `created: false`. Foli also recognizes
unchanged bibliography entries without an identifier. Different arXiv versions share one record.

Batch JSON includes `data.created`, `data.failed` and `data.results` in input order. Each row
has a zero-based `index`, `input` (null for bibliography entries), and either `data` or `error`.
On mixed success, the exit code is 5. Check each result before retrying. A failed automatic export
also returns 5 and leaves the saved records available. A dry run writes nothing.

Use the UUID from `data.id` or an existing citation key as `$id` in these examples.

```sh
foli history "$id" --json
foli refresh "$id" --dry-run --json
foli refresh "$id" --if-revision "$revision" --json
foli formula --set "auth.lower + year" --id "$id" --dry-run
foli formula --set "auth.lower + year"
foli regenerate "$id" --json
foli regenerate "$id" --apply --json
```

Use the revision from the last `show` as `$revision`. A refresh reports `changes` and
`protected` fields. Each comparison has the field name, the saved value in `target` and
the proposed value in `source`. `history --json` includes original entries and provider responses.
These can contain private data, including file paths in imported bibliographies.

## Organizing and finding references

A tag is a label that you can apply to many references. A collection groups references for
browsing or export. A reference can belong to several collections. Use a slash for nesting.
For example, `Thesis/Methods` appears under `Thesis`. The parent includes each reference once,
even when several children contain it. Empty collections disappear automatically.

In the TUI, choose a reference or select several with `v` or `Space`. Preview the change with
one of these commands, then press `y` or `Enter` to confirm. Press `u` to review an undo.

| Task | TUI commands |
| --- | --- |
| Apply or remove a tag | `:tag analysis`, `:untag analysis` |
| Add or remove a membership | `:collect Thesis/Methods`, `:uncollect Thesis/Methods` |
| Apply a metadata patch | `:bulk {"year":2024,"publisher":"Example Press"}` |
| Browse and filter | `c` or `:collections`, `:tags`, `:saved` |

In a browser, press `j` or `k` to move, `Enter` to filter and `Esc` to close. On narrow terminals
the list takes the full screen. Tags and collection paths match without regard to case. Merging
combines memberships and notes.

In the CLI, `tags` and `collections` in a JSON patch replace the entire list. Use `add_tags`,
`remove_tags`, `add_collections` or `remove_collections` to preserve unrelated memberships.

```sh
foli tags --json
foli collections --json
printf '%s\n' '{"add_tags":["analysis"],"add_collections":["Thesis/Methods"]}' |
  foli update key1 key2 --stdin --dry-run
```

### Queries and saved searches

Use `/` in the TUI or `foli search` in a shell. Plain words also search tags, collection names
and Markdown notes. Try `tag:analysis`, `collection:"My Thesis"`, `note:"proof idea"`
or `year:2015..2025 has:pdf`. Use `:then title` after `:sort year desc` to break ties by
title, or `:then off` to clear the second sort. Citation keys break any remaining ties.

Toggle `:fuzzy` or pass `--fuzzy` to allow one insertion, deletion, substitution or adjacent
transposition in unquoted metadata words of 4–48 letters. Phrases, identifier and membership
filters, and PDF text retain their usual matching rules.

```sh
foli search 'tag:analysis' --sort year --desc --secondary title --save 'Reading list'
foli saved --json
foli search --saved 'Reading list' --limit 20
foli search --saved 'Reading list' 'author:smith'
foli saved --remove 'Reading list'
```

Use `:save-search Reading list`, `:load-search Reading list` and `:delete-search Reading list`
in the TUI. Saving under an existing name replaces that search. Foli saves the query, search
modes, trash view and sort order. It recomputes matches each time and ignores pagination
when saving.

### Notes and editors

Press `n` or use `:note` to edit the current reference’s Markdown. Press `Ctrl-S` to save or
`Esc` to discard edits. Notes are stored in the library and its backups. The `notes` field
is private to Foli. The separate bibliographic field `extra.note` goes into TeX exports.

```sh
foli note key1
foli note key1 --stdin < reading.md
foli note key1 --edit
foli cite key1 key2 --format pandoc
```

`--edit` runs `VISUAL` or `EDITOR` on a temporary Markdown file. Use a command that waits for
editing to finish. If another process updates the record, Foli refuses to overwrite the change
and reports where it kept your draft. To copy a Pandoc citation for a selection, use `:copy pandoc`.

### PDF text and DOI discovery

Indexing is optional. Both extraction features require Poppler’s `pdftotext`. Scans without
a text layer need OCR elsewhere.

```sh
foli index-pdf key1 key2
foli index-pdf                         # all active references
foli search 'pdf:"fixed point"'
foli search 'convergence' --full-text
foli extract-doi ./paper.pdf --json
```

In the TUI, `:index-pdf` indexes the current reference or selection. `pdf:` searches just the
PDF index. Toggle `:full-text` to include it in plain word searches. Extracted text lives in
a separate search index in SQLite and is included in backups. Detaching or relinking a file
invalidates its index entry. Run indexing again after changing files externally. Foli allows
45 seconds and 16 MiB of extracted text per file.

Use `:doi /path/to/paper.pdf` or drop an absolute PDF path into the terminal and press
`Enter`. Foli looks for DOI candidates on the first two pages locally. Remove unrelated IDs
before pressing `Enter` to look them up. The PDF stays in place. Attach it with `F` if needed.

## PDF downloads

Foli tries arXiv or the publisher first. If that fails, **the default fallback sends the DOI to
Sci-Hub**. It sends no publisher cookies, credentials or local record details. An arXiv record
can supply a related publication DOI. Without a DOI the fallback is skipped.

If every source fails, Foli opens the paper on Sci-Hub in your browser so that the
[Foli extension](#automatic-saves-with-the-foli-browser-extension) can transfer the PDF. This
includes automatic downloads after an import. If you don't use the extension, set
`scihub_extension = false` under `[downloads]`.

Sci-Hub mirrors come and go, so `scihub_urls` lists several. Foli tries them in order and stops
at the first valid PDF. Each failed mirror appears in the download's attempts. If every mirror
fails, add a working one to the list. An older configuration with a single `scihub_url` still works.

To fetch one paper directly from Sci-Hub, use `foli download KEY --provider scihub` or
`:download scihub` in the TUI. Foli uses the DOI, tries the mirrors in order, and checks and
attaches the PDF automatically without opening a browser. Use `--provider first_party` or
`:download first_party` to try only arXiv or the publisher. The provider must be enabled in
`downloads.providers`. The choice applies only to this job, even if Foli restarts.

### Automatic saves with the Foli browser extension

The optional [extension](extension/manifest.json) transfers a PDF directly to Foli
when the Sci-Hub page shows it in your browser. Your browser's save dialog setting
still applies to other downloads. To try the unpacked extension from this checkout,
use the browser that Foli opens.

- In Brave, open `brave://extensions`, enable **Developer mode**, choose **Load unpacked**
  and select the entire `extension` directory. If Brave is your system default, Foli
  already uses it. Otherwise set `browser = "brave"` under `[viewers]` in Foli's config.
- In [Firefox](https://extensionworkshop.com/documentation/develop/temporary-installation-in-firefox/),
  open `about:debugging#/runtime/this-firefox`, choose **Load Temporary Add-on** and
  select `extension/manifest.json`. Repeat after restarting Firefox.
- In [Chrome](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world),
  open `chrome://extensions`, enable **Developer mode**, choose **Load unpacked** and
  select the `extension` directory.

If upgrading from version 1.0, reload the extension from your browser's extension
manager and restart Foli using the new binary. Grant the extension access to
`127.0.0.1`, `sci-hub.st`, `sci-hub.se` and their mirror subdomains. Run
`foli download KEY --browser extension` or `:browser extension`. Complete any
interactive verification in the tab. Once Foli validates the PDF, the extension
closes the paper tab. It leaves the tab open if the transfer fails, you pin it,
or you navigate elsewhere.

Foli also opens the extension by itself when all the sources of a download fail, including
downloads that start after an import. This needs a DOI and `scihub` among the sources tried, so
`--provider first_party` never opens it. Foli waits up to ten minutes for each paper, and other
queued downloads start afterwards. Use `:cancel` to stop waiting. To turn this off, set
`scihub_extension = false` under `[downloads]` and restart the TUI.

Foli serves a one-time local page to identify the tab and the job. The extension
waits up to ten minutes for the requested DOI on `sci-hub.st` or `sci-hub.se`.
The first configured mirror must be one of these. The extension fetches the HTTPS
PDF from the mirror or its subdomains and sends the bytes to Foli over loopback
using a one-time token. Foli validates the PDF and attaches it without creating
a copy in Downloads. Browser cookies stay in the browser.

If the local page stays open, check the extension's site access. If the mirror uses
another file host or the page never shows a PDF, cancel the job, close its tab and
try `:browser scihub` to save manually. Cancelling in Foli stops the transfer. Close
the tab too to stop the extension waiting for a PDF.

### Saving a PDF from the browser

Some pages refuse automated requests or need your sign-in, for example through a university
library. `foli download KEY --browser` opens the DOI or arXiv page in your browser instead.
`--browser scihub` opens the paper on the first mirror in `scihub_urls`. Save the PDF from the
browser into your downloads folder. Foli waits up to 10 minutes, checks the new PDF against the
reference like any download and attaches it. Files that were already in the folder and PDFs of
other papers are ignored. The browser's copy stays where it was saved. In the TUI, run `:browser`
or `:browser scihub` on the current reference, and `:cancel` to stop waiting.

Foli watches the XDG download folder (`XDG_DOWNLOAD_DIR` in `~/.config/user-dirs.dirs`), or
`~/Downloads`. Set `browser_directory` under `[downloads]` to watch another folder. Pages open
with `xdg-open`, or with the `browser` command under `[viewers]`.

To use only first-party sources, set `providers = ["first_party"]` under `[downloads]` in
`~/.config/foli/config.toml`. To stop automatic requests for future imports, set
`on_identifier_import = false`. Explicit requests still work with the configured providers.
An empty list disables all providers. Restart the TUI after changing these settings.

| Task | TUI | CLI |
| --- | --- | --- |
| See progress, sources and failure reasons | `:downloads` | `foli downloads --json` |
| Download or retry a paper | `:download` | `foli download ITEM --json` |
| Download directly from Sci-Hub | `:download scihub` | `foli download ITEM --provider scihub` |
| Save through the extension | `f` then `b` or `:browser extension` | `foli download ITEM --browser extension` |
| Cancel a queued or active job | `:cancel` | `foli download ITEM --cancel` |
| See the saved file and its source | `f` | `foli show ITEM --json` |

The TUI acts on the current reference. In the CLI, use a citation key or UUID for `ITEM`.
The CLI waits for requested files. You can inspect or cancel them from a second terminal.
To skip retrieval for a single import, use `foli add 1706.03762 --no-download` or
`foli import --stdin --no-download`. Previews, duplicates, manual JSON entry, imported
bibliographies and metadata refreshes never start automatic downloads.

An automatic download failure returns exit code 5. The reference and citation key are saved.
In JSON, inspect `data.download` for a single addition or each new row’s `data.download` and
the batch’s `data.download_failures`. The `attempts` list describes unsuccessful sources, even
when a later one worked. Use `foli download ITEM` to retry just the PDF.

One job runs at a time per library. Opening the TUI restarts interrupted transfers from the
beginning. Failed and cancelled jobs wait for an explicit retry. Repeated requests skip an
existing PDF for the same identifier and version. A manually attached PDF counts as the
paper unless its label contains “supplement”. Downloads preserve existing files, annotations
and primary attachment choices.

Foli limits PDFs to 200 MiB, checks that Poppler can read the file and compares identifiers
found in its metadata. A mismatch appears in the attempt details. Some PDFs contain no
identifiers, so check the document if the source is uncertain. Sites that require interactive
sign-in or JavaScript may fail.

## Bibliography support

Manual exports support `biblatex`, `bibtex`, `csl-json`, `ris` and `text`. In the TUI, press
`x` and cycle formats with `b`, or use `:export ris` or `:copy text`. CSL-JSON uses the citation
key as each record’s ID. Plain text uses one built-in author–date style. Non-TeX formats
use the Unicode fields and omit LaTeX overrides.

```sh
foli export --collection Thesis --format csl-json --output thesis.json
foli export --id key1 --id key2 --format ris --output references.ris
foli cite key1 --format text
```

For an automatic project bibliography, include **both** profiles below in `config.toml` to
keep the global file as well. Defining an export list replaces the default list. Automatic
profiles support BibTeX and BibLaTeX. Use a unique path per profile and choose either
`scope = "all"` or `collection`. Run `foli export --auto` to generate the files immediately.

```toml
[[exports]]
scope = "all"
format = "biblatex"
path = "~/Library/references.bib"

[[exports]]
collection = "Thesis"
format = "bibtex"
path = "~/Thesis.bib"
```

Foli preserves supplied keys, converts names and accents to Unicode, and retains math and protected
capitalization as LaTeX overrides. It supports `@string` definitions and one level of `crossref`.
Unrecognized entry types use the closest Foli type. Undefined macros remain literal, `xdata` is
not expanded and `ids` does not register extra aliases. Some formatting in fields such as
`note` and `series` is lost on export. Check the warnings and use `history` for the original text.
Review imported TeX before compiling it, particularly when the bibliography came from someone else.

### Published corrections

If several Foli installations share a library, upgrade each of them before linking
corrections. Older builds cannot read references with the new `is_correction_of` relation.

Keep the original and its correction as separate references. To link them, give the original
key first and the correction key second.

```sh
foli correction streetFibrationsBicategories1980 streetCorrectionFibrationsBicategories1987
foli export --id streetFibrationsBicategories1980
```

In the TUI, move to the original work and run `:correction KEY` with the correction's key.
The details panel shows **Corrections** on the original and **Corrects** on the correction.
Use `:remove-correction KEY` or `foli correction ORIGINAL CORRECTION --remove` to unlink them.
Both references and all other relations are preserved.

Foli stores an `is_correction_of` relation on the correction, targeting the original.
You can also supply it in the `relations` list for `add` or `update`. The `correction` command
edits just that link. Its `--if-revision` option checks the correction's revision.

Exporting a work includes its active corrections once each, even outside the selected
collection. Exporting just the correction leaves out the original. Generic `is_related_to`
links never expand an export. Citation commands still use only the requested keys.

BibLaTeX exports put the correction keys in the original's `related` field in publication
order, with `relatedtype = {erratum}`. With Biber and a style that prints related entries,
citing the original prints its corrections alongside it. Classic BibTeX exports include
both records and warn you to cite both keys. CSL-JSON, RIS and text list separate records.

## Recovery

### Trash and undo

Press `d` to review the change, then `y` or `Enter` to confirm or `Esc` to cancel. Trashed references retain
their keys and files. Use `T` to find them, then `d` to restore them. From the CLI, pass one or more keys.

```sh
foli trash key1 key2
foli restore key1 key2
foli undo --dry-run --json
foli undo
```

Undo survives restarts. Each trash, restore, bulk metadata update or key regeneration is one step.
For a bulk update, pipe one JSON patch to `foli update key1 key2 --stdin`. This applies the same
metadata to both items. Change identifiers, relations and citation keys individually.
Scripts can pass the preview's `data.token` to `foli undo --if-action TOKEN`. A newer action or a
conflicting edit prevents the entire undo. Single metadata edits, imports, attachment changes,
merges and permanent removal have no undo step.

To permanently delete references, highlight one or select several, then press `D`. This works in
the library, skipping the trash, and in Trash. Review the list with `j` and `k`. Files stay on
disk by default.
Press `f` to include eligible copies and review which files will be deleted or kept.
Confirm with `y` or `Enter`, or cancel with `Esc`. **Permanent deletion cannot be undone.**

From the CLI, only references in the trash can be purged. Preview with
`foli purge KEY --dry-run`, then use
`foli purge KEY --confirm`. Files stay on disk unless you also request `--delete-files`. Only
unmodified copies made by Foli and unused by other references are eligible for deletion.

### Check the library

Use `:diagnostics`, `:check` and `:recover` in the TUI or the following commands in a shell.

- `foli diagnostics` shows storage paths, schema version, counts and pending work.
- `foli check` inspects the database, search index, keys, exports and attachments. Changes such as
  PDF annotations produce warnings. Missing files produce errors and may have suggested matches
  by checksum. Use `foli attachment relink ITEM ATTACHMENT PATH` after reviewing a match.
- `foli check --rebuild-index` rebuilds the search index and checks the library again.
- `foli recover` retries pending automatic exports. Opening the TUI also retries them.

### Back up and restore

Run `:backup` or `foli backup` to create a verified snapshot in `~/.local/share/foli/backups/`.
Choose another location with `foli backup --directory DIR` or set `directory` under `[backups]` in
`config.toml`. Keep it outside the attachment folders, preferably on a separate disk.

Each snapshot contains the database, configuration, a SHA-256 manifest and all referenced files,
including linked files, files in [named folders](#behavior-worth-knowing) and those of references in
trash. These directories are unencrypted and unsigned. Keep them private and restore only trusted snapshots. The database copies made automatically
before schema upgrades lack attachments and cannot be used with `restore --backup`.

Use the snapshot directory printed by `foli backup` (or `data.path` with `--json`). The destination
must be new or empty. This example opens the restored library inside a subshell so your regular
library stays active after you quit.

```sh
snapshot="/path/to/snapshot"
restored="$HOME/foli-restored"
foli backup --verify "$snapshot" &&
foli restore --backup "$snapshot" --to "$restored" && (
    unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME XDG_CACHE_HOME
    export HOME="$restored"
    foli check && foli
)
```

The restored home uses its own `~/Library`, and `~/Attachments/NAME` for each named folder.
Automatic exports and downloads are disabled. Review the saved configuration under `$restored/.config/foli/original-config/` before re-enabling any
external paths or commands.

## Behavior worth knowing

- **Global bibliography.** Each change rewrites `~/Library/references.bib`. Foli refuses to replace a
  file there that it did not generate. The change is still saved and the exit code is 5. Move the
  file, configure another path, or run `foli export --auto --force` to replace it. Earlier versions
  wrote `~/Library.bib`. Foli no longer updates that file, so point your documents to the new path.
- **Citation keys.** Keys never change on their own. Renaming or merging keeps old keys as aliases,
  which BibLaTeX documents can still cite. Classic BibTeX has no aliases, so Foli warns instead.
- **Math and capitalization.** Fields hold plain Unicode, so `$` and `{` are escaped on export. Use a
  field override such as `{"overrides": {"title": "On {HoTT} and $\\infty$-groupoids"}}`. If the
  field changes later, exports pause until you set the override again or remove it with `null`.
- **Attachments.** A file from elsewhere is copied into `~/Library` under a name such as
  `Displayed Categories - Ahrens and Lumsdaine (2019).pdf`. A file already in that folder is linked in
  place and keeps its name. Attaching never overwrites files. Detaching leaves the file on disk.
  To delete the file too, press `D` in the files list or use
  `foli attachment remove ITEM ATTACHMENT --delete-file`. This also deletes files linked in place and
  cannot be undone. Foli refuses if another attachment uses the file or it changed after it was
  attached. Annotating a file is fine. After moving the folder, change `directory` below. After
  moving a single file, relink it with `l` in the files list or `foli attachment relink`.
- **File names.** Editing a reference does not rename its files. `r` in the files list or
  `foli attachment rename` does so for copies made by Foli.
- **More folders.** To keep some files outside `~/Library`, for example because you sync it to a
  phone, name their folder under `[attachments.folders]` below. Attach a file from `~/Books` as usual
  and Foli links it in place, shown as `books: Topology.pdf`. Opening, searching, checking,
  relinking and backups work as for other files, but Foli never renames or deletes files in these
  folders. Copies and downloads still go to `~/Library`. Each attachment stores the folder's name
  and a path inside it, so after moving the folder you only change the setting. Keep the name, and
  use folders that do not contain each other or `~/Library`.
- **Upgrades.** Before upgrading the database, Foli saves a verified copy in
  `~/.local/share/foli/backups/`.
- **Merging.** Files of both records are kept. Preview conflicts with `foli merge TARGET SOURCE --dry-run`. To keep the target's values when fields conflict, pass `--keep-target`. The
  absorbed record is kept in the database, but there is no command to undo a merge.

## Configuration

`~/.config/foli/config.toml` is optional. Foli uses these defaults when the file is absent.

```toml
lock_timeout_ms = 5000
theme = "catppuccin-mocha"  # or "terminal"

[citekeys]
formula = "auth.lower + shorttitle(3,3) + year"

[[exports]]
scope = "all"
format = "biblatex"        # or "bibtex"
path = "~/Library/references.bib"
automatic = true

[attachments]
directory = "~/Library"
filename = "{title} - {authors} ({year})"   # also {key}

# [attachments.folders]                     # none by default
# books = "~/Books"

[downloads]
on_identifier_import = true
providers = ["first_party", "scihub"]
scihub_urls = ["https://sci-hub.st", "https://sci-hub.se"]
scihub_extension = true                   # open the browser extension if every source fails
# browser_directory = "~/Downloads"         # for --browser; default: the XDG download folder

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
browser = "firefox"                         # web pages

[clipboard]
command = ["xclip", "-selection", "clipboard"]
```

Change keys in `~/.config/foli/keybindings.toml`. A listed action gets exactly the given keys, and an
empty list disables it. Press `?` to see every action. The names are `down`, `up`, `page_down`,
`page_up`, `first`, `last`, `search`, `sort`, `reverse`, `details`, `add`, `import`, `collections`, `note`, `fetch`, `edit`, `attach`, `files`,
`open`, `open_url`, `copy_key`, `copy_menu`, `export`, `visual`, `toggle`, `trash`, `purge`, `toggle_trash`, `undo`,
`clear`, `refresh`, `command`, `help`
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
