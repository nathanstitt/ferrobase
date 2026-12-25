# The fixtures of the built-in filter

These messages are for the tests of the built-in filter (plan mail-3, Task 8; `tests/filters_builtin.rs`). Each file
was written by hand. No file was copied from outside this repository. The files have the licence of the repository
(MIT). All names use reserved domains (RFC 2606). The addresses use the documentation ranges `192.0.2.0/24` (RFC 5737)
and `2001:db8::/32` (RFC 3849). The executable parts are a few bytes of ASCII text, not a program.

The tests use `a.test` as the domain of the app (`our_domains`).

| File | What it holds | The heuristic |
|---|---|---|
| `clean.eml` | A plain message from `b.test`, with a link to an IP address inside other text | none |
| `no-date.eml` | No `Date` field | `no_date` |
| `no-message-id.eml` | No `Message-ID` field | `no_message_id` |
| `own-domain.eml` | A `From` of `a.test` (the test sets a DMARC `fail`) | `own_domain_dmarc_fail` |
| `display-name.eml` | The display name `support@bank.test` on an address of `b.test` | `display_name_address` |
| `executable.eml` | An attachment `invoice.exe` | `executable_attachment` |
| `many-recipients.eml` | 30 addresses in `To` and 21 in `Cc` (51) | `many_recipients` |
| `ip-link.eml` | A body that is only the link `http://192.0.2.7/login?id=7`, with white space around it | `ip_link_only` |
| `all.eml` | Each of the heuristics above in one message (the test sets a DMARC `fail` and the DNSBL zones) | all |
