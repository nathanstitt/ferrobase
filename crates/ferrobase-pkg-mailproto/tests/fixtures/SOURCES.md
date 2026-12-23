# The test messages

Each file in this directory was written by hand for the mail-2 plan (Task 5). No file was copied from outside this
repository. The files have the licence of the repository (MIT).

All names, addresses and host names use the reserved domain `example.test` (RFC 2606) or `other.test`. The addresses in
the IP literal use the documentation range `192.0.2.0/24` (RFC 5737).

The signatures and the attachment bytes are not real:

- `dkim-signed.eml`: the `b=` and `bh=` values of the `DKIM-Signature` header are not a valid signature.
- `smime-signed.eml`: the `application/pkcs7-signature` part is base64 of a short ASCII text, not a CMS structure.
- `attachments.eml`, `forwarded.eml`, `broken-boundary.eml`, `related.eml`: the PDF, DOCX, EXE and PNG parts are a few
  bytes that start with the magic number of the format, then ASCII text.

| File | What it holds |
|---|---|
| `plain.eml` | One `text/plain` part; an RFC 2047 subject; 25 `References` ids; two `Received` headers |
| `alternative.eml` | `multipart/alternative`: `text/plain` and `text/html`, both quoted-printable |
| `related.eml` | `multipart/related`: an HTML body (no text part) and a `cid` image with no name |
| `attachments.eml` | `multipart/mixed`: a text part, a PDF, a DOCX and an `.exe` |
| `forwarded.eml` | Two `message/rfc822` parts: one with a text body, one with a `multipart/mixed` body |
| `text-parts.eml` | `multipart/mixed`: a text part, a base64 `text/csv` attachment and a `text/html` attachment (Task 12) |
| `forwarded-b64.eml` | A `message/rfc822` part with `Content-Transfer-Encoding: base64` (plan B6) |
| `calendar.eml` | `multipart/alternative` with `text/calendar; method=REQUEST` |
| `charsets.eml` | Text in a charset that does not exist (with bytes that are not UTF-8), ISO-8859-1 and Shift_JIS |
| `broken-boundary.eml` | A `multipart/mixed` whose close delimiter is cut |
| `no-headers.eml` | Two lines of text: no header and no blank line |
| `many-parts.eml` | `multipart/mixed` with 300 leaf parts (`p001` to `p300`) |
| `nested.eml` | `message/rfc822` nested 50 times |
| `nested-100.eml` | `message/rfc822` nested 100 times |
| `own-ar.eml` | Two `Authentication-Results` headers of `mx.example.test` (one folded, with a comment), one of `other.test` |
| `dkim-signed.eml` | A `DKIM-Signature` header (folded) |
| `smime-signed.eml` | `multipart/signed` with a preamble and a `application/pkcs7-signature` part |
| `search-docx.eml` | `multipart/mixed` (Task 13): a text part and a real DOCX that holds the word `quarterly` and not the word `quarter` (`docs/a.docx` with "the first quarter of" changed to "the first season of"); the from name `Wilhelmina` and the subject word `Budget` are in no other field |
| `served.eml` | `multipart/mixed` (Task 10): a text part, an inline SVG with a script, an inline HTML part that is not the body, and a text attachment whose RFC 2231 name has CR, LF and NUL |

## Documents of the extraction adapter (`docs/`, Task 11b)

Each document holds the word `ferrobase` in its text. The test `crates/ferrobase/tests/mailproto_extract.rs` reads them.

Source: the ODF sources of omnidoc (`testdata/odf/src/` of omnidoc at commit
`95d2972411061d3ce15209ec3fba8be15a0b155b`, licence MIT, omnidoc's own work). One word of each source was changed to
`ferrobase`:

- `sample.fodt`: "the first quarter." became "the first quarter of ferrobase.";
- `sample.fodp`: "The new product ships" became "The ferrobase product ships";
- `sample.csv`: the item "Gizmo" became "ferrobase".

Tool: LibreOffice 26.8.3.1 (`082986e0cae7a351ff1aec9515dba3c453aec5c0`), macOS,
`soffice --headless --convert-to <format>`.

| File | Made from | LibreOffice filter |
|---|---|---|
| `a.odt` | `sample.fodt` | `writer8` |
| `a.docx` | `sample.fodt` | `Office Open XML Text` |
| `a.rtf` | `sample.fodt` | `Rich Text Format` |
| `a.epub` | `sample.fodt` | `EPUB` |
| `a.pdf` | `sample.fodt` | `writer_pdf_Export` |
| `a.ods` | `sample.csv` | `calc8` |
| `a.xlsx` | `sample.csv` | `Calc Office Open XML` |
| `a.xls` | `sample.csv` | `MS Excel 97` |
| `a.odp` | `sample.fodp` | `impress8` |
| `a.pptx` | `sample.fodp` | `Impress Office Open XML` |

Written by hand for this plan (licence of this repository):

| File | What it holds |
|---|---|
| `a.csv` | The rows of omnidoc's `sample.csv`, with the item "Gizmo" changed to "ferrobase" |
| `a.tsv` | The same rows, with tabs |
| `a.md` | A heading, one paragraph and a list |
| `a.html` | A heading, one paragraph and an image whose URL has the mark `{PORT}`: the test writes the port of its own listener there (test X6) |
