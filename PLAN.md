# Foli implementation plan

Foli is a personal, Linux-first reference manager with an interactive terminal interface (TUI) and a command-line interface (CLI) for scripts and AI agents. Both use the same local library. Reading, editing, searching, attaching files, importing bibliography entries and exporting work offline. Identifier lookup and PDF downloads require a connection.

Foli starts with an empty SQLite database. It can link individual files already in `~/Library`. It does not scan that directory on startup or depend on a Zotero installation, database, export or migration. Better BibTeX provides the inspiration for configurable citation keys. Exact compatibility with another application's output is outside the project scope.

All six milestones are implemented. See the [user guide](README.md) for terminal controls, CLI commands, import and refresh workflows, PDF downloads, backup, recovery and configuration.

## First usable release

Run `foli` to browse the library interactively, or use a subcommand such as `foli search "category theory" --json` from a script. Either interface can add a reference, attach a file and retrieve the citation key. Foli updates `~/Library/references.bib` after changes from either interface. Accepted identifier imports with a DOI or arXiv ID also queue PDF retrieval by default.

| User goal | Acceptance test |
| --- | --- |
| Automate a workflow | With the TUI open, run a CLI import without a terminal, parse the JSON response, repeat the import, search and export the returned ID. Verify one item, one key, matching TUI results and an updated global bibliography. |
| Add by identifier | Paste a DOI URL, an arXiv ID, a repeat and a malformed input together. Preview successful lookups, flag the duplicate, show the failure and retry it independently. |
| Paste bibliography entries | Paste BibTeX and BibLaTeX offline. Preserve supplied keys, names, math and protected capitalization. Report malformed entries individually. |
| Maintain a global bibliography | Start without a bibliography. Save, edit, trash and restore an item. Check the default file after each change. Simulate an interrupted write and verify that the last complete export survives. |
| Export references | Export a selection or the whole library as BibTeX and BibLaTeX. Compile sample documents using both outputs. Repeating the same export produces identical bytes. |
| Configure citation keys | Preview and change the formula, then add a record. Verify that existing keys stay fixed and subset exports preserve suffixes. Rename a key and verify the old key remains searchable and reserved. |
| Attach files | In a temporary attachment folder, add a new PDF and a supplement, reuse an existing file in place, and check that no file gets overwritten. Move the folder, change one setting and reopen all three files. |
| Search and sort | Search titles and any contributor's name, narrow by year, then sort by title, first author or year in either direction. Changes to a record immediately affect results. |
| Protect the library | Restore a snapshot to an empty folder, verify attachments and compare citation keys and exported records with the original. |

## Proposed design

These defaults assume a single user, a local library and a writing workflow that uses `.bib` files.

| Decision | Starting point | Reason |
| --- | --- | --- |
| Interfaces | One `foli` executable with a TUI and CLI subcommands | People can browse interactively while scripts and agents use structured commands. |
| Implementation | Rust with Ratatui, Crossterm and clap | Use Ratatui and Crossterm for the interactive interface and clap for command parsing and help. |
| Storage | SQLite via rusqlite, versioned migrations and FTS5 | Transactions, constraints, structured queries and text search fit in one local database. |
| Metadata | Relational fields inspired by CSL-JSON, plus JSON for uncommon fields | Keep commonly queried fields easy to index and preserve provider-specific detail. |
| Attachments | Store new files directly in `~/Library` with names generated from the reference. Reuse existing files in place. | Keep readable filenames and use the preferred external viewer. |
| Bibliography | Automatically export all active items as BibLaTeX to `~/Library/references.bib` | Cite new references immediately from any project that uses this file. |
| Configuration | TOML for preferences and export profiles | Keep machine-specific paths separate from portable library data. |
| Concurrency | Serialize writes per operation, with no daemon | A CLI command can update the library while the TUI is open. |

### Components

- **Core** owns validation, identifier resolution, citation keys, search, attachments, import, export and backup. All writes go through the same operations.
- **TUI** handles keyboard input, navigation and rendering. Keep network requests and large file operations off the input loop. Preserve selections and unsaved edits when a lookup finishes. Restore the terminal on exit or error.
- **CLI** dispatches subcommands before starting the TUI. Use the same core operations, configuration, search syntax and validation. Never require an agent to simulate keystrokes or edit SQLite directly.
- **Providers and exporters** each map between an external format and the internal record. Keep a small set of saved responses and expected outputs for repeatable offline tests.
- **Concurrent changes.** Hold a shared-library write lock only during a mutation and its file finalization. Keep prompts, network calls and lengthy file preparation outside it. Use SQLite transactions, bounded lock waits and record revisions. Refresh the TUI after another process commits. Preserve unsaved edits and report a conflict if the record changed underneath them.
- **Background work.** Record pending work in the same transaction as its triggering edit. Claim jobs atomically so two processes cannot run the same job. The TUI resumes interrupted work at startup. CLI mutations wait for their automatic export and requested downloads by default, reporting any pending or failed work separately from committed changes. Read-only commands never start jobs. Recover interrupted file operations before retrying and skip cancelled jobs.

## CLI for scripts and AI agents

Running `foli` with no arguments opens the TUI on an interactive terminal. Without a terminal, show usage and exit if no subcommand was given. Every subcommand runs without prompts. Provide `foli --help`, per-command help and examples of JSON inputs, outputs and errors.

```sh
foli add 10.1038/nature14539 --json
foli search 'year:2015 "deep learning"' --sort year --limit 10 --json
foli import --format biblatex --stdin --dry-run --json < papers.bib
foli import --format biblatex --stdin --json < papers.bib
```

Use the immutable item UUID returned as `data.id` by `add` for later operations. The examples below assume the caller stored it in `$id`.

```sh
foli show "$id" --json
foli cite "$id" --format latex --json
foli attach "$id" "./paper.pdf" --json
foli export --id "$id" --format biblatex --output - > selected.bib
revision=$(foli show "$id" --json | jq -r '.data.revision')
printf '%s\n' '{"year":2015}' | foli update "$id" --stdin --if-revision "$revision" --json
```

### Automation contract

- **Discovery and selection.** Accept UUIDs and exact citation keys or aliases. Return the UUID, primary key and record revision in item results. Never choose a write target by fuzzy matching. Search supports deterministic sorting, `--limit` and `--offset`. An empty search succeeds with an empty list.
- **Structured output.** With `--json`, write one JSON object to stdout with `schema_version`, `data`, `warnings` and `error`. Provide stable error codes, a human-readable message and a retryable flag. Keep progress and logs on stderr. Disable color in JSON. Raw bibliography output via `--output -` is mutually exclusive with `--json`.
- **Input and retries.** Support manual creation and partial updates from JSON on stdin, plus batch bibliography import. An update only changes supplied fields. Use `--if-revision` with the revision from the last read to reject stale writes. Return the existing item for an exact identifier repeat, with `created: false`. Detect duplicate attachments by content. Report ambiguous matches for review. Return results per input in batch order.
- **Side effects.** Support `--dry-run` for imports and mutations. Show planned changes without writing library data, files or jobs. Allow `--no-download` on identifier imports and `foli download` for an explicit retry. Require explicit confirmation flags for permanent deletion and overwriting a manual export. Open external viewers only on an explicit `open` command.
- **Exit codes.** Use 0 for success, 1 for operational failure, 2 for invalid input, 3 for a missing item, 4 for a conflict or busy library and 5 for partial success. If the record was saved but an export or download failed, return 5 with the saved ID and the failed step so callers can retry just that step.

## Library layout and data model

Respect the XDG environment variables. Use the following defaults when they are unset. Allow attachment, bibliography and backup locations to be configured separately.

| Location | Contents |
| --- | --- |
| `~/.config/foli/` | `config.toml`, `keybindings.toml` and optional `theme.toml` |
| `~/.local/share/foli/` | `library.sqlite3` including the optional PDF text index and a separate `backups/` directory |
| `~/.local/state/foli/` | Logs and saved TUI preferences |
| `~/.cache/foli/` | Reserved for rebuildable caches |
| `~/Library/` | Regular attachment files |
| `~/Library/references.bib` | Automatically generated global bibliography |

```toml
[attachments]
directory = "~/Library"
filename = "{title} - {authors} ({year})"
```

```text
~/Library/
  Displayed Categories - Ahrens and Lumsdaine (2019).pdf
  Displayed Categories - Ahrens and Lumsdaine (2019) - Supplement.pdf
```

Store each attachment path relative to the configured directory. Moving the directory requires updating only `directory`. Keep backups outside the attachment folder and allow a separate disk as the backup destination.

| Entity | Fields and constraints |
| --- | --- |
| Items | Immutable UUID, increasing record revision, type, title, abstract, publication title, publisher, issued date with precision, sortable year, volume, issue, pages, edition, language, URL, extra fields, created/updated/deleted timestamps |
| Contributors | Item ID, role, position, given name, family name, name particles and suffix, or a literal organization name. Preserve ordering within each role. |
| Citation keys | Item ID, globally unique key, primary flag and creation time. Store primary keys and aliases together. Enforce at most one primary per item with a partial unique index and require one when saving. |
| LaTeX overrides | Item ID, field, explicit LaTeX value and a snapshot of the Unicode value used when the override was set. One override per item and field. |
| Item relations | Source item ID, relationship type and target item ID. Prevent self-links and duplicate relationships. |
| Identifiers | Item ID, scheme, original value and normalized value. Index the scheme and normalized value for duplicate checks. |
| Attachments | Attachment ID, item ID, original filename, relative path, origin (copied, linked in place or downloaded), media type, version or label, last observed size, modification time and checksum. Allow at most one primary file per item. Record provider and retrieval time for downloads. |
| Pending work | Job type, target item or export profile, state, attempt count, next attempt and last error. Combine redundant export requests for the same profile. |
| Import history | Item ID, provider, retrieval time and original response. Record which fields the user has edited. |
| Organization | Tags and collections with many-to-many membership, optional parent collection, Markdown notes and saved queries. Parent collections are inferred from slash-separated paths. |

Start with journal articles, conference papers, preprints, books, chapters and theses. Allow missing dates and year-only dates. Keep authors local to a record. Enable SQLite foreign keys on every connection. Use numbered schema migrations and take a verified snapshot before upgrading an existing database.

## Workflows and edge cases

### 1. Import and edit

1. Press `a` in the TUI or use `foli add` and `foli import` in the CLI. Accept raw identifiers, common identifier URLs or one or more BibTeX/BibLaTeX entries. Accept one identifier per line. Parse bibliography records locally, preserving supplied keys and original field text. Show errors per entry. Start with DOI and arXiv, then add ISBN and PMID. Add ADS Bibcodes if needed.
2. Normalize according to the scheme, preserving the original text. Check the current batch and the library for existing identifiers before fetching.
3. For identifier lookups, use DOI.org CSL-JSON, the arXiv API, Open Library or PubMed EFetch. Apply timeouts, bounded retries and provider rate limits. Report each lookup independently.
4. Preview editable results in the TUI or request a CLI preview with `--dry-run`. For exact duplicates, return the existing record. Suggest likely matches by title, author and year. Merge only after reviewing field conflicts, keys and attachments.
5. Save each accepted item and its related rows in one transaction. Offer manual entry when metadata is unavailable. On refresh, show changed fields and protect local corrections.

Keep independently citable preprints, conference papers and journal articles as separate entries. Link them using relations such as `is_preprint_of`, `is_version_of`, `is_translation_of`, `is_supplement_to` and `is_related_to`. Group arXiv revisions under one item as versioned attachments by default. Allow a separately cited revision to have its own record. Distinguish a requested new revision from a repeated import.

#### Automatic PDF downloads (Milestone 5)

When enabled, queue a background download for each accepted identifier import as part of saving the item. Skip rejected previews, duplicate imports and items with the requested version already attached. Limit concurrent downloads and show progress per item. On restart, recheck attachment state before retrying interrupted jobs.

```toml
[downloads]
on_identifier_import = true
providers = ["first_party", "scihub"]
```

1. **First party.** For a DOI, check the publisher's full-text links from the record or the DOI landing page. For an arXiv ID, request the PDF from arXiv, respecting any specified version. Try one source at a time and stop at the first valid PDF.
2. **Sci-Hub.** If the official source has no usable PDF, requires sign-in, returns invalid content or fails after bounded retries, try each configured Sci-Hub mirror in order using the paper's DOI, stopping at the first valid PDF. Use a DOI from the imported metadata when available. If there is no DOI, report that the fallback was skipped. Send only the identifier to the fallback, keeping publisher credentials, cookies and local metadata private. Users can remove `"scihub"` from the list to disable this step.
3. **Save the file.** Stream each candidate to a temporary file with size and time limits. Check that it parses as a PDF and compare available document identifiers with the requested publication. Flag mismatches for review. Discard HTML, incomplete files and failed transfers. Recheck for existing attachments and compare checksums before saving. Apply the same naming and collision rules as manual attachments in `~/Library`. Never overwrite a local copy. Make the paper primary unless the user already chose another attachment.
4. **Report the result.** Show the successful source or a reason for each failed attempt. Keep the reference and citation key even if no PDF is available. Let the user retry from the item or attach a local file with `F`. Cancellation and local write errors stop the job without contacting another provider.

### 2. Citation keys and export

#### Configurable citation keys

Use the [Better BibTeX citation key formula](https://retorque.re/zotero-better-bibtex/citing/) as the default. Let users edit it in TOML or through the TUI. Keep the attachment filename template independent.

```toml
[citekeys]
formula = "auth.lower + shorttitle(3,3) + year"
```

For *Displayed Categories* by Ahrens and Lumsdaine (2019), the following settings illustrate the available choices.

| Formula | Result |
| --- | --- |
| `auth.lower + shorttitle(3,3) + year` | `ahrensDisplayedCategories2019` |
| `auth.lower + year + shorttitle(1,0).lower` | `ahrens2019displayed` |
| `auth + '-' + year` | `Ahrens-2019` |

Start with a documented subset of [Better BibTeX functions and filters](https://retorque.re/zotero-better-bibtex/citing/formulas/). Support `auth`, `year`, `shorttitle(n,m)`, quoted text, concatenation with `+`, grouping, fallback with `||` and the `.lower` and `.upper` filters. The default takes the first author's surname in lowercase, capitalizes up to three title words, and appends the year when available. Use a literal creator name for organizations. If the result is empty, offer a key derived from the item ID.

- **Preview.** Show proposed keys for selected items as the formula changes. Identify invalid syntax or unsupported functions and keep the last valid setting. Never execute a formula as arbitrary code.
- **Assign once.** Preserve keys supplied in pasted bibliographies. Flag conflicts for review. Generate missing keys when saving items. Check primary keys and aliases across the entire library, including trash. Try the base key first, then append `a`, `b`, and so on. Resolve batch collisions in input order regardless of lookup completion order.
- **Keep citations stable.** Both exporters and the TUI copy action use the stored key. Editing metadata or changing the formula leaves saved keys intact. Offer manual editing and a “Regenerate keys” action for selected items. Preview old and new keys, flag collisions and warn about citations in existing documents before applying changes.
- **Retain aliases.** On rename or merge, keep former keys as searchable aliases of the surviving item. Prevent another item from claiming them. For BibLaTeX with Biber, support alias export through `ids` and verify it by compiling a test document. For classic BibTeX, warn about references that may need updating and show the old-to-new mapping.

#### Mathematical metadata and LaTeX

Store searchable metadata in Unicode. Preserve explicit math and capitalization braces from pasted entries. Let users preview the serialized entry and set an optional LaTeX override for an individual field, for example `Introduction to {HoTT}` for the title `Introduction to HoTT`. Apply the override once during export, without double escaping.

If the underlying Unicode field changes, compare it to the saved snapshot. Flag the override as stale and offer to update, keep or discard it. Pause affected automatic exports until resolved and keep the last complete file available.

#### Bibliography export

Implement separate BibTeX and BibLaTeX field mappings. Test names with particles, corporate authors, Unicode, protected capitalization, math, TeX special characters, incomplete dates and fields that a target format cannot represent. Report any lost fields. Keep local paths and private notes out of exports by default.

Foli generates `~/Library/references.bib` directly from its database. The default profile includes every active item. Create the file on the first save, then update it after relevant edits, merges, deletions and restores. Group rapid changes into a single export. Sort by primary citation key, write a temporary file beside the destination and replace it atomically after success. On failure, show the error and keep the export pending. Manual exports can target a selection or the whole library.

```toml
[[exports]]
scope = "all"
format = "biblatex"
path = "~/Library/references.bib"
automatic = true
```

Users can add profiles with `collection = "Thesis"` in place of `scope = "all"` and choose a project-specific path. Each profile has its own destination.

### 3. Attachments and recovery

When the user presses `F`, accept a file path and show the proposed destination before saving. Pressing `Enter` opens the primary attachment in the system's default application. Allow a configured viewer per file type and a picker for secondary files.

- **New files from outside the attachment folder.** Copy the file directly into `~/Library` using the configured template. Leave the source untouched. Stage the copy, verify its checksum and finalize it without overwriting an existing file. Record the actual filename in SQLite.
- **Files already in the attachment folder.** Link the selected file in place. Preserve its name, including exceptions to the template. Never rename or delete linked files automatically.
- **Author formatting.** Use the surname for one author, `Ahrens and Lumsdaine` for two, and `Ahrens et al.` for three or more. Use literal names for organizations. Fall back to `Unknown author`, `n.d.` and the citation key for missing authors, year and title respectively.
- **Filename safety.** Preserve the extension, including `.pdf`, `.epub` and `.djvu`. Clean path separators and unsafe characters and shorten long titles to fit the filesystem. Allow a label such as `Supplement` before the extension. If a name is taken, offer to reuse identical content or append a number such as ` (2)` for a distinct file.
- **Metadata edits.** Keep saved filenames stable. Offer an explicit rename with a preview for Foli-created copies. Update the stored path after success.

Treat external edits, including annotations, as normal. A checksum describes the last observed contents. An attachment keeps its ID when the contents change. During an integrity check, report changes, use checksums to suggest matches for missing files and offer to relink them. Leave unrelated files alone.

Move deleted entries to recoverable trash with their attachments and keys intact. Permanent removal unlinks attachments by default. Offer separate confirmation to delete a Foli-created file only when no other entry references it. Support undo for bulk edits and moves to trash.

For a versioned backup, pause changes, take a SQLite snapshot and include configuration and all referenced files, including linked files, with a checksum manifest. Verify the backup. Test restoring into isolated directories with automatic exports and downloads paused so the test cannot affect live files.

### 4. Search and navigation

Use FTS5 for titles, contributors, abstracts and publication names. Use indexed SQL predicates for years, keys, identifiers and attachment presence. Keep the text index updated in the same transaction as metadata edits and provide a rebuild operation. Include tags, collections and notes in metadata searches.

- Match plain text across fields with accent-insensitive search. Support quoted phrases and field filters such as `author:knuth year:1980..1990`, `title:"neural networks"` and `has:pdf`. Combine organization filters such as `tag:thesis collection:Methods`.
- Search all contributors and citation key aliases. Sort by title, first author's surname, publication year, primary citation key or date added. Use Unicode-aware natural sorting, a stable tie-breaker and unknown years last.
- Give the results table most of the screen. Show active sort, selection count, citation key and attachment availability. Remember columns, widths, sort and panel visibility. Allow toggling details and the collection sidebar. Switch to full-width views on narrow terminals.

#### Keyboard controls

Provide Vim-style modes with a visible mode indicator. Map keys to named actions in `keybindings.toml`. Reuse CLI command names in the TUI command line where practical. Suppress normal-mode shortcuts during text input, including multiline pastes.

| Mode | Default controls |
| --- | --- |
| Normal | `j` / `k` move, `gg` / `G` jump to first or last, `a` adds, `e` edits, `f` lists files, `F` attaches, `Enter` opens, `x` exports, `?` shows help |
| Insert | Edit form fields or paste text. Review before saving. |
| Search | `/` starts incremental search, `Enter` accepts the query |
| Visual | `v` starts selection, `Space` toggles individual rows, copy and export apply to the selection |
| Command | `:` opens the command line for actions such as `:add`, `:export`, `:check`, `:backup` and `:quit` |

Use `Esc` to return to the previous view. Bind `y` to copy the primary key immediately. Offer a separate copy menu on `Y` for configurable citation commands such as `\cite{key1,key2}`, formatted bibliography entries, DOI, URL and attachment path. Report clipboard failures in the TUI.

## Delivery sequence

### Milestone 1 — Core library, CLI and bibliography

- [x] Create the Rust workspace, SQLite schema, per-operation write coordination, migrations and isolated test directories. Start with a fresh database and no pre-existing bibliography.
- [x] Build the CLI with help, JSON output, stdin input, dry runs and documented exit codes. Implement manual `add`, `show`, `update`, `search`, `cite` and `export`. Test without a terminal, including invalid input and missing records.
- [x] Implement creating, reading, editing and deleting records, contributor names, item relations, LaTeX overrides, configurable citation keys and aliases. Test collisions across renames, merges and trash.
- [x] Build separate BibTeX and BibLaTeX exporters and automatic global BibLaTeX export. Test deterministic output, atomic replacement and failed writes.
- [x] Compile small sample documents with BibTeX and BibLaTeX/Biber. Include math, protected acronyms, accents, name particles, suffixes, organizations, incomplete dates and aliases where supported. Check for unresolved citations.

### Milestone 2 — Everyday TUI workflow

- [x] Build the results table, editor, search, sorting, key preview, multi-selection, clipboard actions and export preview. Add configurable bindings, command mode and help.
- [x] Support multiple attachments, naming, in-place linking, relinking and external viewers in both interfaces. Include CLI `attach` and `open`. Test collisions, externally annotated files, paths with spaces and a moved attachment directory.
- [x] Run concurrent CLI and TUI edits. Verify automatic refresh, rejection of stale revisions, preservation of unsaved changes and a current global bibliography.
- [x] Launch `foli`, create a record, attach and open a test PDF, find it by surname, copy the key and verify the generated bibliography. Test terminal resizing and restoration on exit or error.

### Milestone 3 — Import and review

- [x] Add DOI and arXiv lookup, offline BibTeX/BibLaTeX import, batch previews, duplicate review and metadata refresh in both interfaces. Test CLI `add` by identifier and `import --stdin`, including repeated requests and partial failures.
- [x] Test malformed entries, unavailable providers, mixed lookup results and out-of-order responses using offline fixtures. Verify that pasted records preserve supplied keys and LaTeX formatting.
- [x] Add formula editing with validation and preview, explicit key regeneration and warnings for stale field overrides.

### Milestone 4 — Recovery and first usable release

- [x] Implement trash, undo for bulk edits, integrity checks, diagnostics, verified backup and isolated restore. Include CLI `trash`, `restore`, `check` and `backup` commands.
- [x] Test interrupted writes, recovery of pending exports, schema upgrades and offline operation. Restore a snapshot and compare attachment checksums, key aliases and generated bibliographies.
- [x] Pass all first-release acceptance tests using an isolated library. No existing research project or external reference manager is required.

### Milestone 5 — Automatic PDF downloads

- [x] Add the persistent download queue, provider order, per-item progress, cancellation, retry and resume on startup. Test `--no-download`, explicit CLI retries and job ownership across processes. Keep successful metadata imports usable after any download failure.
- [x] Simulate publisher success, a login page followed by Sci-Hub fallback, a missing DOI, invalid content and failure of both providers. Verify the first valid result stops further requests.
- [x] Interrupt a batch, restart Foli and check for duplicate files, lost jobs and leftover partial files. Verify filenames, source information and protection of locally edited PDFs.

### Milestone 6 — Refinements

- [x] Add ISBN and PMID lookup, tags, collections, saved searches, bulk editing and optional per-collection export profiles.
- [x] Add Markdown notes, optional fuzzy search, secondary sorting and editor integration.
- [x] Index extracted PDF text separately and make searching it opt-in. Explore DOI extraction from dropped PDFs.
- [x] Add CSL-JSON, RIS and formatted citations as needed.

Defer a browser extension, built-in PDF reader, annotation editor, plugins, multi-device editing and word processor integration until a concrete workflow warrants them.

## Technical references

- [DOI content negotiation](https://www.crossref.org/documentation/retrieve-metadata/content-negotiation/)
- [SQLite FTS5](https://www.sqlite.org/fts5.html) and [online backup API](https://www.sqlite.org/backup.html)
