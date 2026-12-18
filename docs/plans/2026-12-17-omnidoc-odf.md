# omnidoc: ODF Text Documents, Spreadsheets and Presentations (odt, ods, odp) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** omnidoc opens OpenDocument files (`odt`, `ods`, `odp`) and converts them to each output format that it writes, text included. The Ferrobase mail package then indexes the text of an ODF attachment with no reader of its own (Ferrobase mail spec, section 10.6.1).

**Architecture:** This plan is for the omnidoc repository (`/Users/nas/code/omnidoc`), under its `CLAUDE.md` and `CONTRIBUTING.md`. A new module `crates/omnidoc/src/odf.rs` reads an ODF package with `omnidoc-zip` and `omnidoc-xml` (no new dependency): the `mimetype` entry, `META-INF/manifest.xml` (to refuse an encrypted file), `content.xml` (the body), `styles.xml` (only the page size of a presentation and the numbered list styles), and the pictures that the body names. It builds HTML, as the PPTX, RTF and XLSX frontends do (fact A5), and `open_detected` gives that HTML to `html_document`. `Format` gets `Odt`, `Ods`, `Odp` (read only, as `Xls`), with names, extensions, MIME types and content detection. Each case that the reader does not read is skipped with one `tracing::warn!` line and a test, and is listed in `FEATURES.md`.

**Tech Stack:** Rust (stable, 1.92 or later), the omnidoc workspace crates `omnidoc-zip` and `omnidoc-xml`. No new crate.

**Spec:** Ferrobase `docs/specs/2026-12-17-mail-package-design.md` (approved 2026-12-17): sections 10.6.1 (the item "ODF: a change in omnidoc"), 29 (row omnidoc-odf), 30 (ruling 17), 33 (the `omnidoc` row). The ODF standard: OASIS OpenDocument 1.3, Part 3 (schema) and Part 2 (packages). This plan cites omnidoc at `7ad27e80` (`origin/main`). The models of form: Ferrobase `docs/plans/2026-12-17-dav-1a.md` (branch `dav-design`) and `docs/plans/2026-12-17-sync-2d-1-rpc.md` (branch `sync-2d-design`).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. The rules of omnidoc's `CLAUDE.md` and `CONTRIBUTING.md` apply; where this plan and those files differ, those files win.

1. Ruling: the work is on the branch `odf-read` in a new worktree `/Users/nas/code/omnidoc-odf`, made from `origin/main` (`7ad27e80`), with one PR to `main` that merges when CI passes (omnidoc rule: "each engine feature or sub-project is its own branch and PR from `main`"). The main worktree `/Users/nas/code/omnidoc` has changes that are not committed (on `main`); this plan does not touch them — omnidoc's rules — none.
2. Ruling: `Format` gets `Odt`, `Ods`, `Odp`; `caps` gives `(true, false)` for each (read only, as `Xls` and `Heic`) — spec 10.6.1 asks for text extraction; an ODF writer is a separate feature — a caller that converts to ODF gets `UnsupportedOutput`; the item goes into `docs/BACKLOG.md`.
3. Ruling: the names. `parse`: `odt` and `ott` give `Odt`; `ods` and `ots` give `Ods`; `odp` and `otp` give `Odp` (a template has the same body). `from_path` the same with the dot. `from_mime`: `application/vnd.oasis.opendocument.text` and `…text-template` give `Odt`; `…spreadsheet` and `…spreadsheet-template` give `Ods`; `…presentation` and `…presentation-template` give `Odp`. `mime()` gives the first of each. The other ODF types (`graphics`, `chart`, `formula`, `text-master`, `database`) stay `Unknown` and are added to the list of "known types that omnidoc does not read" — spec 10.6.1 names the three — none.
4. Ruling: detection. `classify_opc` (fact A4) reads the `mimetype` entry: a value equal to one of the six MIME types of ruling 3 gives its format, as the EPUB check does. A zip with `content.xml` and `META-INF/manifest.xml` and no `mimetype` entry reads the media type of the root entry (`manifest:full-path="/"`) of the manifest — ODF 1.3 Part 2, section 3.3 ("the mimetype file … should be present"; the manifest root entry is required) — one more read for a damaged file.
5. Ruling: flat ODF (`fodt`, `fods`, `fodp`: one XML file, no zip) is not read in this plan: it has no `content.xml` (the spec's source) and needs an XML sniff. It goes into `docs/BACKLOG.md` with its reason — the spec names the three zip formats — a flat ODF attachment has no text in the Ferrobase index.
6. Ruling: an encrypted package (a `manifest:encryption-data` element for `content.xml` in the manifest) is the error `OdfError::Encrypted` ("the ODF file is encrypted"); the open fails — a password is not in scope (omnidoc has no password input for DOCX either) — none.
7. Ruling: the body to HTML, the fullest mapping that `content.xml` gives with no layout engine of its own:
   - `text:h` gives `h1`…`h6` by `text:outline-level` (1 when absent, 6 above 6); `text:p` gives `p`; `text:span` gives its text; `text:s` gives `text:c` spaces (default 1, at most 1000); `text:tab` gives a tab; `text:line-break` gives `br`; `text:soft-page-break`, `text:bookmark*`, `text:reference-mark*` give nothing.
   - `text:list` and `text:list-item` give `ol` when the list style (an automatic style of `content.xml` or a style of `styles.xml`) has `text:list-level-style-number` at that level, else `ul`; `text:list-header` gives an item with no marker.
   - `table:table` gives a `table`; `table:table-row` and `table:table-cell` give `tr` and `td`; `table:number-columns-spanned` and `table:number-rows-spanned` give `colspan` and `rowspan`; `table:covered-table-cell` gives nothing; `table:number-columns-repeated` and `table:number-rows-repeated` repeat a cell or a row, with trailing empty cells and rows dropped, and at most `MAX_EXPANDED_CELLS = 1_000_000` cells for each document (then the rest of the table is skipped with a log line).
   - `text:a` gives `a` with its `xlink:href` (the HTML pipeline never fetches a link).
   - `draw:frame` gives the content of its `draw:text-box`, or of its `draw:image`: a picture of the package (`Pictures/…`, PNG, JPEG, GIF, SVG) becomes an `img` with a `data:` URL (the model of PPTX, fact A5); a picture that is not in the package, or of another format, is skipped with a log line.
   - Fields (`text:date`, `text:time`, `text:page-number`, `text:sequence`, `text:author-name`, …) give their stored text. `text:note` gives a marker in the text and the note body in a list at the end of the document (`section` with the class `notes`). `office:annotation` (a comment) is skipped with a log line. `text:tracked-changes` gives nothing (the body already holds the current text); a deletion region (`text:changed-region` with `text:deletion`) is not shown.
   - The styles of runs and paragraphs (fonts, colours, sizes) are not read; this is a log line for each document and an entry in `FEATURES.md` — omnidoc rule "implement the fullest behaviour" and "degrade honestly"; a style reader is a large separate feature — a converted ODF has the structure and the text, not the look; the BACKLOG has the item.
8. Ruling: a spreadsheet gives, for each `table:table` of `office:spreadsheet`, an `h2` with the sheet name and the table. A cell gives its text paragraphs; a cell with `office:value` and no text gives the value. A sheet that `styles` hide (`table:display="false"` in its table style) is still given, with a log line — the hidden state is a style — a hidden sheet's text is in the output.
9. Ruling: a presentation gives one `section` for each `draw:page`, with the frames in document order; the page size is the size of the page layout of the master page of the first `draw:page` (`style:page-layout-properties` `fo:page-width`, `fo:page-height` in `styles.xml`), given to `with_page_size_first` as the PPTX frontend does (fact A5). Speaker notes (`presentation:notes`) are skipped with a log line and a BACKLOG item — the PPTX frontend does not read notes either — the notes of a talk are not in the text.
10. Ruling: the limits: each part at most `MAX_PART_SIZE = 256 MiB` decompressed and all parts at most `512 MiB` (the values of `epub.rs`, fact A6); the depth of nested elements at most 256 (deeper content is skipped with a log line) — the input is hostile (CONTRIBUTING: "think that its input comes from an attacker") — a real document deeper than 256 levels loses its deep part.
11. Ruling: the tests make their ODF inputs in the test with `omnidoc_zip::writer::Writer` (fact A3; CONTRIBUTING: "make test inputs in the test"); three real files go into `testdata/odf/` and the snapshot test records their outputs. Controller ruling (2026-12-17): the implementer makes the three files (`sample.odt`, `sample.ods`, `sample.odp`) with LibreOffice, from sources committed beside them in `testdata/odf/src/`: `sample.txt` (headings, paragraphs and a list, as plain text) → `soffice --headless --convert-to odt`; `sample.csv` (a header row, text, numbers and a date) → `soffice --headless --convert-to ods`; `sample.fodp` (a flat-XML ODF presentation, a text file, with two pages and a title and a text frame on each) → `soffice --headless --convert-to odp`. The commands are in `testdata/odf/src/make.sh`. If LibreOffice is not installed, `make.sh` writes the three files as minimal ODF zips (`mimetype` first and stored with `zip -X -0`, then `META-INF/manifest.xml`, `content.xml` and `styles.xml` from `testdata/odf/src/min/<type>/`, with `zip -X -r`). `testdata/odf/README.md` names, for each file, its source, the tool (LibreOffice and its version, or `make.sh` with no LibreOffice), and the licence: the files and their sources carry omnidoc's own licence (MIT, the repository's `LICENSE`). The `.txt` and `.csv` sources are also corpus inputs (the corpus test reads each file of a known format, fact A8) and get their own snapshots; `.fodp` and `make.sh` are not a known format and are skipped — omnidoc's test rules — no owner files are needed; a file that LibreOffice writes can change with its version, so the README records the version.
12. Ruling: the Ferrobase pin does not move in this plan. Ferrobase has no omnidoc dependency yet; mail-2 adds it with `rev` = the merge commit of this PR (spec 10.6.1, 33). Task 5 reports the commit id — spec 29 ("the Ferrobase pin then moves to that commit") — none.

### Owner questions

None open. The real ODF files of ruling 11 are made by the implementer (controller ruling, 2026-12-17).

## Global Constraints

- Work in `/Users/nas/code/omnidoc-odf` on the branch `odf-read` (ruling 1). Use absolute paths. Never write in `/Users/nas/code/omnidoc` (it has work that is not committed), in Ferrobase or in tinycld. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt`.
- The commands of omnidoc: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (stable Rust 1.92 or later). CI also runs `cargo check --target armv7-unknown-linux-gnueabihf` and `cargo audit`; no task adds native code or a dependency (CONTRIBUTING, the two hard constraints).
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: a new name first gets a body that gives a wrong answer, the assertion fails, then the code is written. `todo!()` is not permitted. Each skip path and each limit is mutation-checked: the implementer removes the check, runs its test, sees it fail on the assertion, and puts the check back (the commit body names each check so tested).
- **Test rules.** No test sleeps. No time bound except a hang guard on a failure path. No random input. No network (omnidoc rule: tests are hermetic). A test that writes files uses a `tempfile` directory with mode 0700. A test asserts the exact text it expects, not only "some text" (omnidoc TESTING rule: assert the specific value).
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is skipped" has a twin that sees X read.
- A failing check is fixed at its root cause. Never get a pass by a second run, a skip or a larger limit.
- No `unwrap()`, no `expect()`, no `unreachable!()` on a production path. No `unsafe`. Each public item has a doc comment.
- **Degrade honestly** (omnidoc rule). Each skip of ruling 7, 8, 9, 10 writes one `tracing::warn!` line that names the ODF element, and a test covers it.
- No new process-wide state.
- **Never skip a spec feature.** The three formats, their `Format` values and their MIME entries are required.
- **Known-breakable files.** Each task names the existing tests that its change can turn red (each exhaustive `match` on `Format`, the tests of `Format::all()`, the CLI's format list, the corpus snapshots) and fixes each.
- `FEATURES.md` gets the shipped feature in the same PR; `docs/BACKLOG.md` gets each deferred item with its reason (rulings 2, 5, 7, 9).
- Documents, comments and commit messages use ASD-STE100 Simplified Technical English. A commit message names no AI tool and tells why. One commit for each task at least. The PR body is short; it gives the reasons and the rejected alternatives (omnidoc rule).

## Review Focus

1. **A hostile ODF:** a `content.xml` of 300 nested `text:span`, a table with `table:number-columns-repeated="16384"` on 1,048,576 repeated rows, a zip bomb part, an encrypted file. Each opens or fails within the limits with its log line or `Encrypted`; no step expands the repeats. [Task 3: O8-O10; Task 2: O4]
2. **A spreadsheet with merged cells, values with no text, and two sheets.** Each sheet has its `h2`, spans are `colspan`/`rowspan`, a value cell gives its value. [Task 3: O6, O7]
3. **A text document with a numbered and a bulleted list, a footnote, a comment and a tracked deletion.** The numbered list is `ol`, the note body is at the end, the comment and the deleted text are not in the output and each has its log line. [Task 2: O2, O3]
4. **Detection:** an `odt` with no `mimetype` entry, an `odg` (graphics), and a DOCX with a `mimetype` entry. The first is `Odt` from the manifest, the second is `Unknown`, the third stays `Docx`. [Task 1: D3, D4]
5. **A presentation with two pages, a picture and notes.** Two sections, the page size of its page layout, the picture as a `data:` URL, the notes skipped with a log line. [Task 4: P1-P3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | — | `crates/omnidoc/src/{format.rs,detect.rs}`, each exhaustive `match` on `Format` (the implementer lists them; `crates/omnidoc-cli` if it has one) |
| 2 | `crates/omnidoc/src/odf.rs`, `crates/omnidoc/tests/odf.rs` | `crates/omnidoc/src/{lib.rs,document.rs,error.rs}` |
| 3 | — | `crates/omnidoc/src/odf.rs`, `crates/omnidoc/tests/odf.rs` |
| 4 | — | `crates/omnidoc/src/odf.rs`, `crates/omnidoc/src/document.rs`, `crates/omnidoc/tests/odf.rs` |
| 5 | `testdata/odf/{sample.odt,sample.ods,sample.odp,README.md}`, `testdata/odf/src/{sample.txt,sample.csv,sample.fodp,make.sh,min/…}`, `testdata/snapshots/odf/…` (generated) | `testdata/README.md` (the row `odf/`), `FEATURES.md`, `docs/BACKLOG.md`, `README.md` (the format list, if it has one), this plan (the answers of B1-B4) |

## Where the parts meet

The PR is alone in omnidoc. The main worktree has changes in `crates/omnidoc/src/document.rs` and `crates/docx/*` that are not committed (`git status` on 2026-12-17); when they merge to `main` first, the branch rebases (an arm of `open_detected` is the only shared line).

Ferrobase: mail-2 consumes the merge commit as the `rev` of its git dependency (ruling 12). No Ferrobase file changes here.

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `Format::{Odt, Ods, Odp}`, their names, extensions, MIME types and detection | Task 1 | 2-5, Ferrobase mail-2 |
| `odf::{to_html, OdfError, MAX_EXPANDED_CELLS, MAX_DEPTH}`, `Repr::Odf` | Task 2 | 3, 4 |
| the spreadsheet mapping | Task 3 | 5 |
| the presentation mapping, the page size | Task 4 | 5 |

## Facts of the built code

Checked at `7ad27e80` on 2026-12-17. A fact that turns out different is not a reason to guess: the implementer writes the difference below the item and reports the tasks that it changes.

- **A1.** `crates/omnidoc/src/format.rs`: `Format` (17 values and `Unknown`, `Default`), `ALL: [Format; 17]`, `all()`, `as_str`, `caps` (`Xls` and `Heic` are read only), `valid_input`, `valid_output`, `parse` (names and extensions), `from_mime` (the list of known types that omnidoc does not read; an unknown `text/*` is `Text`), `mime`, `from_path`, `can_convert`.
- **A2.** `crates/omnidoc/src/document.rs`: `Document::open_bytes(data, opts)` (detects), `open_bytes_as(format, data, opts)` (:416), `open_detected(format, data, dir, opts)` (:883-): the `Pptx` arm (:963-974) builds HTML with `crate::pptx::presentation_to_html` and `opts.with_page_size_first(w, h)`; `html_document(&html, opts).map(|d| d.with_format(format))`.
- **A3.** `crates/zip/src/lib.rs`: `Archive::new(data)` (:334), `files`, `File { name, … }`, `read(f, limit)` (:368), `read_partial` (:373). `crates/zip/src/writer.rs`: `Writer` (:18), `dos_time` (:47).
- **A4.** `crates/omnidoc/src/detect.rs`: `detect_format(data, hint)` (:11), `detect_magic` (:34), `classify_opc` (:121-155; the EPUB check reads `mimetype` with `read_partial(f, 64)` and `trim_space_bytes`).
- **A5.** `crates/omnidoc/src/pptx.rs`: the model of a zip frontend (`MAX_PART_SIZE = 256 << 20`, `PptxError` with `#[non_exhaustive]`, the XML decoder `omnidoc_xml::decoder::Decoder`, `omnidoc_xml::dom::{Attr, Token}`, pictures as `data:` URLs with `crate::frontends::base64` :201). `crates/omnidoc/src/rtf.rs:1078-1088` is the model of a skip line (`tracing::warn!("rtf: skipping …")`).
- **A6.** `crates/omnidoc/src/epub.rs`: `MAX_PART_SIZE = 256 << 20` (:21), `MAX_TOTAL_PART_BYTES = 512 << 20` (:24), the read loop (:78-95).
- **A7.** `crates/omnidoc/src/error.rs`: `Repr::{Rtf, Pptx, Epub, …}` (:162-168).
- **A8.** `crates/omnidoc/tests/corpus.rs` and `testdata/README.md`: the snapshot test; `OMNIDOC_UPDATE_SNAPSHOTS=1 cargo test -p omnidoc --test corpus` writes `testdata/snapshots/<input>/{p1.png…,out.md,out.txt,log.txt}`. `inputs` (:43-63) walks each folder of `testdata/` but `snapshots` and `wpt`, skips `README*` and `LICENSE*`, and takes each file whose `Format::from_path` is known (`.txt`, `.csv` are; `.fodp`, `.sh` are not, ruling 5).
- **A9.** `crates/xml/src/decoder.rs`: `Decoder` keeps a `depth` (:11).

## Facts to verify (Part B)

Each is answered by a test before the code that depends on it. The implementer writes the answer below the item.

- **B1 (Task 2).** `omnidoc_zip::writer::Writer` writes a stored (not deflated) first entry `mimetype`, as ODF Part 2 section 3.3 needs, so the tests make real ODF packages. Test **O1**. When it cannot, the tests write the archive bytes with the writer's lower-level API and the implementer writes it here.
- **B2 (Task 2).** The corpus test (fact A8) walks each folder of `testdata/` by extension, so new `.odt`, `.ods`, `.odp` files are found with no change; else Task 5 adds the extensions.
- **B3 (Task 2).** The `tracing` lines of a test can be captured (the crate `testlog`, or the corpus test's `log.txt`), so a skip test asserts its line. Test **O3**.
- **B4 (Task 1).** No exhaustive `match` on `Format` outside `crates/omnidoc` (the CLI, the benches) breaks; the implementer lists each one that does.

---

### Task 1: The three formats and their detection

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts A1, A4; B4.
- Produces:

```rust
// crates/omnidoc/src/format.rs (rulings 2, 3)
pub enum Format { …, Odt, Ods, Odp }
// ALL: [Format; 20]; as_str: "odt", "ods", "odp"; caps: (true, false);
// parse / from_path: odt|ott, ods|ots, odp|otp; from_mime: the six types of ruling 3;
// mime: application/vnd.oasis.opendocument.{text,spreadsheet,presentation}.
// crates/omnidoc/src/detect.rs (ruling 4): classify_opc reads `mimetype`, else the manifest root entry.
```

- [ ] **Step 1: Write the failing tests** (unit tests in `format.rs` and `detect.rs`):
  - **D1 `odf_names_and_types`:** `parse("ODT")`, `parse(".ott")`, `from_path("a.ODS")`, `from_mime("application/vnd.oasis.opendocument.presentation; charset=x")` give their formats; `mime()` and `as_str()` give the values of ruling 3; `valid_input` is true and `valid_output` false for each; `Format::all()` has 20 values.
  - **D2 `other_odf_types_are_unknown`:** `application/vnd.oasis.opendocument.graphics`, `…chart`, `…formula`, `…text-master` give `Unknown`.
  - **D3 `odf_is_detected_from_mimetype_and_manifest`:** a zip (made with `Writer`) with `mimetype` = the text type gives `Odt`; with no `mimetype` and a manifest whose root entry is the spreadsheet type gives `Ods`; with `mimetype` = the graphics type gives `Unknown`.
  - **D4 `docx_stays_docx`:** a DOCX zip that also holds a `mimetype` entry with another text stays `Docx`.
  - **D5 `can_convert_odf_to_text`:** `can_convert(Odt, Text)` passes; `can_convert(Text, Odt)` is `UnsupportedOutput`.
- [ ] **Step 2: Add the values with `caps` `None`** (not readable); run `cargo test -p omnidoc --lib format detect` — Expected: FAIL on D1, D3.
- [ ] **Step 3: Implement.** Until Task 2, `open_detected` gives `UnsupportedInput` for the three (a test, not a panic). Mutation-check D3 (the manifest path), D4 (the order of the checks).
- [ ] **Step 4: Run** `cargo test --workspace`, then `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` — Expected: PASS. Known-breakable: each exhaustive `match` on `Format` (B4), each test of `Format::all()`.
- [ ] **Step 5: Commit**

```bash
git add crates
git commit -m "format: odt, ods and odp, so ODF files are named and detected before the reader exists"
```

### Task 2: The ODF reader and text documents

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts A2, A3, A5, A6, A7, A9; B1, B3.
- Produces:

```rust
// crates/omnidoc/src/odf.rs (rulings 6, 7, 10)
pub(crate) const MAX_PART_SIZE: usize = 256 << 20;
pub(crate) const MAX_TOTAL_PART_BYTES: usize = 512 << 20;
pub(crate) const MAX_EXPANDED_CELLS: usize = 1_000_000;
pub(crate) const MAX_DEPTH: usize = 256;
#[derive(Debug, thiserror::Error)] #[non_exhaustive]
pub(crate) enum OdfError { Zip(omnidoc_zip::Error), NoContent, Encrypted, Xml { element: String, source: omnidoc_xml::dom::XmlError }, TooLarge }
/// The HTML of an ODF package of `format`, and the page size of a presentation.
pub(crate) fn to_html(data: &[u8], format: Format) -> Result<OdfHtml, OdfError>;
pub(crate) struct OdfHtml { pub html: Vec<u8>, pub page_size_pt: Option<(f64, f64)> }
// error.rs: Repr::Odf(OdfError); document.rs: the arm Format::Odt | Format::Ods | Format::Odp.
```

- [ ] **Step 1: Write the failing tests** in `crates/omnidoc/tests/odf.rs` (each input made in the test with `Writer`; the text output from `convert` to `Format::Text`, compared with the exact text):
  - **O1 `a_text_document_gives_its_text`** (B1): headings at levels 1 and 3, two paragraphs with spans, `text:s c="3"`, a tab and a line break: the text output is the exact expected text; the HTML has `h1`, `h3`, `p`, `br`.
  - **O2 `lists_notes_and_links`:** a numbered list (automatic list style with `text:list-level-style-number`) and a bulleted one: `ol` and `ul`; a footnote: a marker in the text and the body at the end; a link: an `a` with its `href`.
  - **O3 `skipped_parts_have_their_lines`** (B3): an `office:annotation`, a tracked deletion, a picture that is not in the package and the styles: none of their text is in the output, and each has its `warn` line; twin: the same document with no such part has no line.
  - **O4 `an_encrypted_package_is_refused`:** a manifest with `manifest:encryption-data` for `content.xml`: `Document::open_bytes` fails with the text "the ODF file is encrypted".
  - **O5 `a_package_with_no_content_is_refused`:** no `content.xml`: `NoContent`.
  - **O11 `fields_give_their_text`:** `text:date`, `text:page-number` and `text:sequence` give their stored text.
- [ ] **Step 2: Add `to_html` that gives an empty body**; run `cargo test -p omnidoc --test odf` — Expected: FAIL on O1.
- [ ] **Step 3: Implement.** Mutation-check O3 (each skip line), O4.
- [ ] **Step 4: Run** `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` — Expected: PASS. Known-breakable: `Repr` matches, the corpus test (no ODF input yet).
- [ ] **Step 5: Commit**

```bash
git add crates
git commit -m "odf: read the text of odt files through the HTML pipeline, as the other zip formats"
```

### Task 3: Spreadsheets, repeats and the limits

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 2.
- Produces: the mapping of ruling 8 and the repeat rules of ruling 7, the limits of ruling 10.

- [ ] **Step 1: Write the failing tests** in `crates/omnidoc/tests/odf.rs`:
  - **O6 `sheets_give_named_tables`:** two sheets `Budget` and `Notes`: two `h2` with the names, each with its table; the text output has the cell texts in row order.
  - **O7 `spans_values_and_repeats`:** a cell with `number-columns-spanned="2"` gives `colspan="2"`; a covered cell gives nothing; a cell with `office:value="3.5"` and no text gives `3.5`; `number-columns-repeated="3"` of a non-empty cell gives three cells; trailing empty repeated rows and cells are dropped (the table has no empty last row).
  - **O8 `a_huge_repeat_is_not_expanded`:** a row of one cell with `number-columns-repeated="16384"` repeated `1048576` times (one element each): the open ends, the output has at most `MAX_EXPANDED_CELLS` cells, and the skip line is written; twin: `MAX_EXPANDED_CELLS - 1` cells are all given.
  - **O9 `deep_nesting_is_cut`:** 300 nested `text:span`: the text of the first 256 levels is in the output and the skip line is written.
  - **O10 `a_part_over_the_limit_is_refused`:** a `content.xml` entry whose declared size is above `MAX_PART_SIZE`: `TooLarge` (the implementer makes it with a stored entry and a size field that the test sets, if the writer allows it; else a unit test of the size check).
- [ ] **Step 2: Run** `cargo test -p omnidoc --test odf` — Expected: FAIL on O6, O7.
- [ ] **Step 3: Implement.** Mutation-check O8 (the cap), O9 (the depth check), O7 (the trailing trim).
- [ ] **Step 4: Run** `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` — Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add crates
git commit -m "odf: read ods sheets, with caps on repeated cells and on depth for hostile files"
```

### Task 4: Presentations

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 2, 3; fact A2.
- Produces: the mapping of ruling 9; `OdfHtml::page_size_pt` given to `opts.with_page_size_first` in the `Odp` arm.

- [ ] **Step 1: Write the failing tests** in `crates/omnidoc/tests/odf.rs`:
  - **P1 `pages_give_sections`:** two `draw:page` with text boxes: two sections in order; the text output has both pages' text in order.
  - **P2 `the_page_size_is_the_layout`:** a page layout of 28 cm × 15.75 cm in `styles.xml`: the first page of the document is 793.7 × 446.5 pt (±0.1); with no layout, the default page size of the HTML pipeline (twin).
  - **P3 `pictures_and_notes`:** a PNG in `Pictures/` named by a `draw:image`: an `img` with a `data:image/png;base64,` URL; `presentation:notes` text is not in the output and has its skip line.
- [ ] **Step 2: Run** `cargo test -p omnidoc --test odf` — Expected: FAIL on P1, P2.
- [ ] **Step 3: Implement.** Mutation-check P2 (no page size), P3 (the notes line).
- [ ] **Step 4: Run** `cargo test --workspace`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` — Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add crates
git commit -m "odf: read odp pages with their page size and pictures"
```

### Task 5: The corpus, the docs and the PR

- [ ] **Step 1:** Write the sources and `make.sh` of ruling 11 in `testdata/odf/src/`, run `sh testdata/odf/src/make.sh` (LibreOffice at `/Applications/LibreOffice.app/Contents/MacOS/soffice` or `soffice` on the `PATH`; else the zip path), write `testdata/odf/README.md` (source, tool and version, licence of each file) and add a row `odf/` to the table of `testdata/README.md`, then run `OMNIDOC_UPDATE_SNAPSHOTS=1 cargo test -p omnidoc --test corpus`, and examine each new snapshot (`out.txt` has the text of each file; each PNG shows the text). No existing snapshot changes (`git diff --stat testdata/snapshots` shows only the new folder).
- [ ] **Step 2:** `FEATURES.md`: "ODF (odt, ods, odp) input: …" with the read parts and each skip of rulings 7-9 named honestly. `docs/BACKLOG.md`: the ODF writer (ruling 2), flat ODF (ruling 5), styles (ruling 7), hidden sheets (ruling 8), speaker notes (ruling 9), each with its reason. The answers of B1-B4 in this plan.
- [ ] **Step 3:** Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo check --workspace --target armv7-unknown-linux-gnueabihf` when the target is installed — Expected: PASS.
- [ ] **Step 4: Commit**

```bash
git add testdata FEATURES.md docs README.md
git commit -m "odf: corpus files, the feature list and the open items"
```

- [ ] **Step 5:** Open the PR to `main` (a short body: why, the rejected alternatives: a separate ODF crate, a styles reader now). Merge when CI passes. Write the merge commit id into Ferrobase spec section 34 ("omnidoc-odf: merged as `<commit>`") through the Ferrobase controller, for the `rev` of mail-2 (ruling 12).

## Self-review

- Spec 10.6.1, the ODF item: text extraction of `odt`, `ods`, `odp` from `content.xml` (Tasks 2-4), `Format` values (Task 1), `Format::from_mime` entries for the three types (Task 1, D1), done and merged to `main` before mail-2's extraction task (Task 5, Step 5), "Ferrobase has no ODF reader of its own" (this work is in omnidoc only).
- Spec 28.3, the extraction line ("a fixture of each omnidoc format (ODF included) gives its text"): the corpus files of Task 5 and the tests O1, O6, P1 give the text that mail-2's worker tests consume.
- omnidoc rules: one branch and PR, tests with each feature, honest degradation with lines and `FEATURES.md`, no new dependency, no native code, the fullest mapping that the body gives (ruling 7) and each deferral in `BACKLOG.md`.
