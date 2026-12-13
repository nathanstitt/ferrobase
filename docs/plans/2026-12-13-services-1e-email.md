# Services Part 1e-3: Email Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A deployment sends the mail of auth and the mail of server code through an SMTP server (STARTTLS, TLS, or plain text to a loopback relay), with texts from templates that the app can replace, and keeps the capture mailer of 1c as the default.

**Architecture:** A new crate `ferrobase-mail` holds the template engine (`minijinja`, no loader, fuel), the message builder (`lettre`, with our own checks of each header value), the SMTP sender (`lettre` over rustls on a runtime of its own, with a semaphore that bounds the connections), and, in `test-support`, an SMTP sink in the process. The auth crate renders its mails from templates (defaults in the crate, overrides in `<app>/mail/`). The binary gets the keys `mail.*`, one `MailService` for each backend that owns the capture mailer or the SMTP sender and gives both the `Mailer` of auth and the `AppMail` of server code, and `ferrobase-js` gets the side request `mail.send`.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `lettre` =0.11.26 (new), `minijinja` =3.1.0 (new), `rustls` =0.23.48 with `ring`, `tokio-rustls` =0.26.6, `tokio`, `zeroize`; the JS of `ferrobase:server`; TypeScript declarations (`client/src/server.d.ts`).

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 7 (binding). An executor also reads sections 3, 5.8 and 6.5 (the build changes of 1e-1 and 1e-2), 12 (rulings 20 to 22) and 13 (item 8, the template syntax `minijinja`, is approved by the owner and binding). Section 7 says that the server-code `mail.send` needs 3a; 3a and 3b are merged into `main`, so this plan builds it. Facts: `docs/plans/2026-12-13-services-1e-email-facts.md` (cited as "fact F<n>" and "fact B<n>"). The model of form: `docs/plans/2026-12-13-services-1e-files.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 20 to 22 apply; these add the details of the plan.

1. Ruling: a new crate `ferrobase-mail` holds the templates, the message builder, the SMTP sender and (feature `test-support`) the SMTP sink; it depends on no crate of the workspace. `ferrobase-auth` depends on it for the templates only; the binary for the rest; `ferrobase-js` does not depend on it (a trait, ruling 17) — the auth crate and the binary both render templates, and the sink is used by the tests of two crates — one more crate.
2. Ruling: `lettre` =0.11.26 with `default-features = false` and the features `builder`, `smtp-transport`, `pool`, `tokio1`, `tokio1-rustls`, `ring`, `webpki-roots`. Not `hostname` (spec section 14 names it): the EHLO name is the host of `http.publicUrl`, and the Message-ID domain is the domain of `mail.from` (fact F11). Not `tracing`: it logs the SMTP lines, which hold addresses (fact F3) — one less crate to vendor and no machine name in a mail — an SMTP server that wants the machine's host name in EHLO gets the public host.
3. Ruling: `minijinja` =3.1.0 with `default-features = false` and the features `builtins` and `fuel`. No `multi_template` (so no `include`, `extends`, `import`, `block`), no `macros`, no `serde`, no loader (fact F4, F12). `UndefinedBehavior::Strict`. A fuel of `TEMPLATE_FUEL` = 50 000 for each render of one part (subject, text, HTML); Task 1 checks that the default reset template takes less than a tenth of it (fact B5) — a template cannot reach a file, loop for ever or build a large text; a typo of a value name fails — an app template that tests a value that can be absent writes `{% if x is defined %}`.
4. Ruling: a JSON value goes into a template through our own conversion (`to_value`): null to none, a bool, a number as `i64`, else `u64`, else `f64`, else its text, a text, an array, an object as a sorted map — the workspace's `serde_json` has `arbitrary_precision`, so the `serde` feature of `minijinja` would see a number as a private struct (fact F13) — none.
5. Ruling: the templates of an app are the files `<app>/mail/<name>.txt` (required) and `<app>/mail/<name>.html` (optional). The first line of a `.txt` file is `Subject: <template of the subject>`, the second line is empty, and the rest is the text. A name is `[a-z][a-z0-9_-]{0,63}`. Each other file in `mail/`, a link, a directory, a file over 64 KiB, an `.html` file with no `.txt` file and more than 128 files stop the load with the path. The load runs with the other inputs of the app (`BackendInputs`) at each start of `serve` and of a `dev` backend, and in `ferrobase build` (spec section 7: "which the build checks"); the build output does not hold the templates — one file for the subject and the text, as in a mail; the app directory is the source, as for the migrations — the format is public (see "For the owner").
6. Ruling: the subject is rendered with no escape and must then be one line of 1 to 512 bytes with no control character; a text or an HTML part over 1 MiB fails the render. A failed render names the template and a fault (`out_of_fuel`, `undefined`, `too_large`, `subject`, `other`) and never the text of `minijinja`'s message, which can quote a value — a header gets no line break from a value; an error holds no value — none.
7. Ruling: `.html` templates escape HTML (the auto-escape callback gives `Html` for a name that ends in `.html`, `None` for each other); the filter `safe` stays — the app writes its templates and decides — an app that marks data `safe` can put HTML of a user into its own mail.
8. Ruling: the values of a template of auth are fixed: `issuer`, `link`, `token`, `code`, `minutes`, `user.name`, and for `impersonation_notice` also `actor` and `at`; a value that a kind does not have is none. The defaults are templates in the auth crate (`AUTH_TEMPLATES`) whose text is the text of 1c, word for word; they have no HTML part. An app file of an auth kind (`mail/reset.txt`) replaces the default; the load renders it with the sample values of its kind, so a name that is not a value of the kind stops the start and the build — spec section 7 — none.
9. Ruling: `Mail` gets `html: Option<String>` and `reply_to: Option<String>`; `MailKind` gets `App` (`"app"`) for a mail of server code in the capture file; the capture line leaves out `html` and `reply_to` when they are none; `Debug` of `Mail` prints the kind only (the subject of an app mail is the app's data) — one capture format for both kinds of mail — none.
10. Ruling: `mail.transport` is `capture` (the default) or `smtp`. Each backend has one `MailService`, which owns the one `CaptureMailer` or the one `SmtpSender` and gives both the `Mailer` of auth and the `AppMail` of server code, so both share the capture file or the connections. `dev` always uses `capture`. The direct path of the CLI (`auth_command.rs`, no server) keeps its `CaptureMailer` and the default templates — one owner of each resource — an operator who runs a mail op of the CLI on a stopped server finds the mail in the capture file.
11. Ruling: `mail.smtp.security` `starttls` is `Tls::Required` (never `Opportunistic`), `tls` is `Tls::Wrapper`, `none` is `Tls::None` and is accepted only when `mail.smtp.host` is `localhost`, an IPv4 literal in `127.0.0.0/8` or `::1` (no DNS lookup). TLS 1.2 or later, the Mozilla roots of `webpki-roots`, the host name of the certificate checked (no `dangerous_*` call). The default port is 465 for `tls` and 587 for the others — a relay cannot strip STARTTLS to read the password; `none` cannot leave the machine — an operator with a private CA on the relay cannot use TLS until a key for a CA file exists.
12. Ruling: the password is the secret key `mail.smtp.password`. The sender asks its `Credentials` for the generation (the `changes()` counter of `Secrets`, fact F20) at each send, and reads the password (a blocking read, on the blocking pool of the sender) only when the generation differs from the generation of its transport; then it builds a new transport and drops the old one when its sends end. In our code the password is only in `Zeroizing<String>`; `lettre` keeps its own `String` copy in the transport (fact F9) — a `secret set` through the socket has effect at the next send with no restart (spec 5.5) — the copy in `lettre` is not erased on drop.
13. Ruling: a username with no password fails each send with `credentials` (the mail of auth is `mail.failed`); the start writes one `warn` that names the two keys and no value — the password can be set later through the socket — none.
14. Ruling: the sender holds a semaphore of `mail.smtp.pool` permits around each send, because the pool of `lettre` bounds only idle connections (fact F7); the pool of `lettre` keeps at most `pool` idle connections for 60 s. A send of server code first takes a permit of a second semaphore of `max(1, pool - 1)` permits, so with `pool` of 2 or more one connection is always free for the mail of auth. The wait for a permit counts toward `mail.smtp.timeoutSeconds` — the mail of auth holds live tokens and must not wait behind app mail; the process has one limit for both (the lesson of 1e-2) — none.
15. Ruling: `SmtpSender` owns a tokio runtime of its own (one worker thread `ferrobase-smtp` and its blocking pool). `send` spawns the work there and awaits the join handle; `send_blocking` spawns it there and waits on a `std::sync::mpsc` channel, so it works on a worker of the mail queue, on a blocking thread and on a plain thread, and never calls `block_on`. Its `Drop` calls `shutdown_background` — the start can run off a runtime (fact F22), and the pool of `lettre` spawns with `tokio::spawn` — one more thread.
16. Ruling: `SendError` is `Refused { code }` (5xx), `Deferred { code }` (4xx), `Tls`, `Network`, `Timeout`, `Credentials`, `Closed`. Its `Display` is fixed text and the code ("the SMTP server refused the mail (550)"). The `Display` and `Debug` of a `lettre` error are never used (fact F8). A log line of mail holds the kind, the code and the transport; never an address, a subject, a body, a password or a reply text of the server — spec section 7 — none.
17. Ruling: server code sends with `mail.send(options)`, a side request `mail.send` with full authority; it is `unavailable_here` at the load, in a guard, a hook, a migration step and in a transaction (`checkTimers`, and `waits_on_a_peer`). `ferrobase-js` defines `trait AppMail`, which the binary implements (the model of `TokenKey`, fact F27) — a send waits on the network, as `fetch` does — none.
18. Ruling: what server code may send: `to` is one bare address (no name, no list); `replyTo` is one bare address; the content is either `template` (an app template that is not a kind of auth) with `data` (a plain object, at most 64 KiB of JSON), or `subject` and `text` with an optional `html`. The From is always `mail.from`; server code sets no other header, no Cc, no Bcc, no attachment. The answer is `{ transport: 'smtp' | 'capture', code: number | null }` — one mail for one call (spec: "sends one mail"); a header that server code cannot set cannot be injected; a template of auth keeps its fixed values — an app that mails a list calls once for each address.
19. Ruling: `mail.sendsPerMinute` (default 60, 1 to 10 000) bounds the sends of server code of the process in a fixed window of 60 s on the clock of the database; a send is counted at its start, also when it fails later. Over the bound the call throws `rate_limited`; in a job, 3a tries it again. The mail of auth is not counted (the throttles of 1c bound it) — a loop in server code cannot flood the relay or burn the sender's reputation — an app that sends more sets the key.
20. Ruling: the errors of `mail.send`: `invalid_request` (a value that the checks refuse), `not_found` (no template of that name), `rate_limited`, `mail_refused` (5xx; the message has the code), `mail_failed` (4xx, network, TLS, time, credentials), `unavailable_here` — a job can tell a permanent refusal from a transient one — the codes are public.
21. Ruling: `CaptureMailer::new` keeps its warning. `serve` with `mail.transport = capture` and a public URL whose host is not `localhost` or a loopback address writes one more `warn` at each start: "mail.transport is capture: this public server sends no mail" — spec section 7 — none.
22. Ruling: in `dev`, the files of `<app>/mail/` join the files that the dev backend reads (`BackendInputs::read`) when a change of such a file restarts the backend (fact B9); else a change of a template needs a restart of `dev`, and the README says so — the dev loop of templates follows the dev loop of server code — none.
23. Ruling: the Message-ID is `<32 lower-case hex of 16 random bytes>@<domain of mail.from>`; the Date is `lettre`'s `date_now` — a Message-ID with `localhost` marks mail as spam at some providers — none.

## For the owner

These decisions are hard to reverse and the spec does not settle them. Each is decided above; the owner can veto.

1. Ruling 5 and 8: the file format of the templates of an app (`mail/<name>.txt` with a first line `Subject: …` and an empty line, `mail/<name>.html`, the names `[a-z][a-z0-9_-]{0,63}`, the auth kind names `reset`, `verify`, `email_change`, `email_change_notice`, `email_in_use`, `email_changed`, `invite`, `password_changed`, `recovery_used`, `mfa_reset`, `impersonation_notice`, `otp`), the fixed value names (with `actor` and `at` for `impersonation_notice`), and strict undefined values.
2. Ruling 19: the new key `mail.sendsPerMinute` (`FERROBASE_MAIL_SENDS_PER_MINUTE`), and the values of the spec's keys: `capture` / `smtp`, `starttls` / `tls` / `none`, the default port 465 for `tls` (ruling 11).
3. Ruling 18 and 20: the API of `mail.send` of server code (the option names, one bare address in `to`, the answer `{ transport, code }`) and the error codes `mail_refused`, `mail_failed`, `rate_limited`.
4. Ruling 9: the capture file gets the kind `app` and the optional fields `html` and `reply_to`.
5. Ruling 2: no `hostname` feature of `lettre`: the EHLO name is the host of the public URL (spec section 14 lists `hostname`).

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e3`, branch `services-1e-email`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container: the SMTP sink runs in the process of the test.
- Edit files only with the Edit and Write tools (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error, `false` or `None`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F25). A test waits on an event: a channel message, a watch value, an answer, a process exit, a ready line, a count of the sink. Time moves only on a `TestClock` that the test moves. No random test: no proptest and no random input; bytes and texts are fixed. The SMTP sink binds `127.0.0.1:0` and keeps its listener for its life; a test gives its port to a child process only while the sink holds it. No test picks a free port and gives it to another process. Each task states these rules again in its line "Test rules".
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment.
- **SQL text is never built from a variable.** This plan adds no SQL; the secret read is `Secrets::get` of 1e-1.
- **Every JS→Rust request is built from null-prototype objects**: the side request with `sideRequest` (fact F29) and primitive fields only; the `data` of a template goes as the JSON text of `safeCopy(data, 0, 'data')`, which copies into null-prototype objects.
- **No secret, address, subject or body text in a log line, a span, an error message, a `Debug` text or an answer.** A line of mail holds the kind, the SMTP code and the transport. The `Display` and `Debug` of a `lettre` error are never used (fact F8). Each new type that holds an address, a subject, a body or a password has a hand-written `Debug`.
- **Bounded work everywhere.** Blocking work (the read of a secret, a file write of the capture mailer, a render) never runs on an async worker: it runs on a blocking thread. A start step that writes keeps the data-directory lock: it stays synchronous in `finish_backend`, never in `spawn_blocking` of `serve`. Each wait has a bound: the connections (ruling 14), the sends of server code (ruling 19), the fuel of a template (ruling 3).
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red: the counts of keys (`crates/ferrobase/tests/serve_settings.rs` `s3`, `crates/ferrobase/tests/config_cli.rs` `x1`), the export count and the stubs of `ferrobase:server` (`crates/ferrobase-js/tests/load.rs`, `crates/ferrobase-js/tests/quickjs_facts.rs`), the recorded build ids (`crates/ferrobase-build/tests/fixture-routes-build-id.txt`, `fixture-native-bundle-ids.txt`) when a bundle input changes, and the tests of the mail of auth (fact F18). A recorded id is recorded again only when the task shows which bundle input changed, and the commit says so.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright (`text_for` goes).
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`. A task that changed `client/` also runs `pnpm --dir client typecheck` and its vitest file.
- **Full suites only at the end of the plan** (Task 10), run by the controller on the Linux machine. A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A name, a subject or an address with `\r\n Bcc:`, a second address after a comma, or text after the address.** Each is refused before `lettre` sees it; nothing is dropped in silence (fact F10). [Task 2, tests M3 and M4]
2. **A relay that does not offer STARTTLS, a certificate of another CA, a certificate of another host name.** The send fails with `tls`; the sink sees no `AUTH` and no `MAIL FROM`. [Task 4, tests E2, E3, E4]
3. **A secret set while the server runs.** The next send uses the new password; the password is read one time for each generation, not at each send. [Task 4, test E8; Task 7, test V5]
4. **A template of the app that loops, builds a large text, uses `include`, or names a value that does not exist.** Fuel, the size limit, the parser and strict mode stop each; the error names the template and holds no value of the data. [Task 1, tests T3, T4, T5, T8, T10]
5. **Server code that sends in a loop from many calls at one time.** The calls past `mail.sendsPerMinute` throw `rate_limited`; at most `pool` connections are open; a mail of auth still gets a connection. [Task 4, test E10; Task 9, tests P3 and P6]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-mail/{Cargo.toml,src/lib.rs,src/templates.rs,tests/templates.rs,tests/facts_1e3.rs}` | `Cargo.toml` (`lettre`, `minijinja`), `Cargo.lock`, the facts file (part B) |
| 2 | `crates/ferrobase-mail/src/message.rs`, `crates/ferrobase-mail/tests/message.rs` | `crates/ferrobase-mail/src/lib.rs` |
| 3 | `crates/ferrobase-mail/src/sink.rs`, `crates/ferrobase-mail/tests/sink.rs` | `crates/ferrobase-mail/{Cargo.toml,src/lib.rs}` |
| 4 | `crates/ferrobase-mail/src/smtp.rs`, `crates/ferrobase/tests/mail_smtp.rs` | `crates/ferrobase-mail/src/lib.rs`, `crates/ferrobase/Cargo.toml` (dev-dependency) |
| 5 | `crates/ferrobase-auth/src/mail_templates/*.txt` (12 files), `crates/ferrobase-auth/tests/mail_templates.rs` | `crates/ferrobase-auth/{Cargo.toml,src/mail.rs,src/service.rs,src/invite.rs,src/otp.rs,src/impersonation.rs,src/account.rs,src/mfa.rs,src/ops.rs,src/stepup.rs,src/test_support.rs}`, `crates/ferrobase/src/{backend.rs,auth_command.rs}` |
| 6 | `crates/ferrobase/src/mail_settings.rs` | `crates/ferrobase/src/{serve_settings.rs,config_command.rs,lib.rs,main.rs,test_server.rs}`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs,config_secret_cli.rs}` |
| 7 | `crates/ferrobase/src/mail_service.rs`, `crates/ferrobase/tests/mail_serve.rs` | `crates/ferrobase/src/{backend.rs,lib.rs,main.rs,build_command.rs,dev/session.rs}`, `crates/ferrobase-auth/src/test_support.rs` (`start_with_mailer`) |
| 8 | `crates/ferrobase-js/src/{mail.rs,web/mail.js}`, `crates/ferrobase-js/tests/mail.rs` | `crates/ferrobase-js/src/{side.rs,shared.rs,pool.rs,web.rs,server_module.js,lib.rs}`, `crates/ferrobase-js/tests/{load.rs,quickjs_facts.rs}`, `client/src/server.d.ts` |
| 9 | `crates/ferrobase/tests/mail_app.rs` | `crates/ferrobase/src/{mail_service.rs,backend.rs}`, `crates/ferrobase/tests/mail_serve.rs` |
| 10 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_mail::templates::{Templates, Fixed, Rendered, TemplateError, RenderFault, to_value, TEMPLATE_FUEL, MAX_SUBJECT_BYTES, MAX_BODY_BYTES}` | Task 1 | 5, 7, 9 |
| `ferrobase_mail::message::{Sender, OutgoingMail, MessageError, parse_address, parse_mailbox, build, MAX_ADDRESS_BYTES}` | Task 2 | 4, 6, 7, 9 |
| `ferrobase_mail::sink::{SmtpSink, SinkOptions, SunkMessage, SinkEvent}` (feature `test-support`) | Task 3 | 4, 7, 9 |
| `ferrobase_mail::smtp::{SmtpConfig, Security, Roots, Credentials, Lane, SmtpSender, Delivered, SendError, is_loopback_host}` | Task 4 | 6, 7, 9 |
| `ferrobase_auth::mail::{AUTH_TEMPLATES, MailValues, MailKind::App, MailKind::name}`, `Mail { html, reply_to }`, `AuthParts::templates` | Task 5 | 7, 9 |
| `ferrobase::mail_settings::{MailSettings, MailTransport}`, `MailSettings::KEYS`, `MailSettings::resolve`, `MailSettings::smtp_config`, `Settings::mail` | Task 6 | 7, 9 |
| `ferrobase::mail_service::{MailService, AuthCredentials}`, `Backend::mail`, `BackendInputs::templates`, `TestAuth::start_with_mailer` | Task 7 | 9 |
| `ferrobase_js::mail::{AppMail, AppMailRequest, AppMailContent, AppMailSent, AppMailRefusal, AppMailFuture}`, `Pool::attach_mail`, the side kind `mail.send`, the export `mail` | Task 8 | 9 |

---

## Stage A: the crate `ferrobase-mail`

### Task 1: The facts, the crate, and the templates **[Security]**

**Files:**
- Create: `crates/ferrobase-mail/Cargo.toml`, `crates/ferrobase-mail/src/lib.rs`, `crates/ferrobase-mail/src/templates.rs`, `crates/ferrobase-mail/tests/templates.rs`, `crates/ferrobase-mail/tests/facts_1e3.rs`
- Modify: `Cargo.toml` (two lines of `[workspace.dependencies]`), `Cargo.lock`, `docs/plans/2026-12-13-services-1e-email-facts.md` (the answers of part B)

**Interfaces:**
- Consumes: facts F1 to F4, F12, F13.
- Produces:

```rust
// crates/ferrobase-mail/src/templates.rs
/// The fuel of one render of one part (ruling 3).
pub const TEMPLATE_FUEL: u64 = 50_000;
/// The largest template file.
pub const MAX_TEMPLATE_BYTES: u64 = 64 * 1024;
/// The most files in `mail/`.
pub const MAX_TEMPLATE_FILES: usize = 128;
/// The longest subject after the render (one line).
pub const MAX_SUBJECT_BYTES: usize = 512;
/// The longest text or HTML part after the render.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// A template that the code gives (the mails of auth): its name, its `.txt` text with the subject line, and the sample
/// values with which an app file of the same name is checked at the load.
#[derive(Debug, Clone, Copy)]
pub struct Fixed { pub name: &'static str, pub text: &'static str, pub sample: fn() -> serde_json::Value }

/// A rendered mail.
#[derive(Clone, PartialEq, Eq)]
pub struct Rendered { pub subject: String, pub text: String, pub html: Option<String> }   // Debug: no field values

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderFault { OutOfFuel, Undefined, TooLarge, Subject, Other }      // Display: out_of_fuel, undefined, …

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("{path}: {message}")] File { path: std::path::PathBuf, message: String },
    #[error("{name}, line {line}: {message}")] Syntax { name: String, line: usize, message: String },
    #[error("the mail template {name} cannot be rendered: {fault}")] Render { name: String, fault: RenderFault },
    #[error("no mail template is named {0}")] NotFound(String),
}

pub struct Templates { /* env: minijinja::Environment<'static>, names, with_html, fixed */ }   // Debug: the names only
impl Templates {
    /// The fixed templates, replaced by the files of `dir` of the same name, and the other files of `dir` (ruling 5).
    /// `dir` that does not exist is no error.
    pub fn load(dir: Option<&std::path::Path>, fixed: &[Fixed]) -> Result<Templates, TemplateError>;
    pub fn render(&self, name: &str, values: &serde_json::Value) -> Result<Rendered, TemplateError>;
    pub fn has(&self, name: &str) -> bool;
    pub fn is_fixed(&self, name: &str) -> bool;
}
/// A JSON value as a template value (ruling 4).
pub fn to_value(json: &serde_json::Value) -> minijinja::Value;
```

**Rules:**
- `Cargo.toml` gets, with a comment for each that names part 1e-3 and the ruling:
  `lettre = { version = "=0.11.26", default-features = false, features = ["builder", "smtp-transport", "pool", "tokio1", "tokio1-rustls", "ring", "webpki-roots"] }` and
  `minijinja = { version = "=3.1.0", default-features = false, features = ["builtins", "fuel"] }`.
- `crates/ferrobase-mail/Cargo.toml`: `[lints] workspace = true`; dependencies `minijinja`, `lettre`, `serde_json`, `thiserror`, `tracing`, `tokio`, `zeroize`, `getrandom` (workspace lines); dev-dependencies `tempfile`. Its feature `test-support` is empty in this task (Task 3 fills it).
- The environment: `Environment::new()` (the default filters and tests of `builtins`), `set_fuel(Some(TEMPLATE_FUEL))`, `set_undefined_behavior(Strict)`, `set_recursion_limit(64)`, `set_auto_escape_callback(|name| if name.ends_with(".html") { Html } else { None })`. No `set_loader`. The env names are `<name>.subject`, `<name>.txt` (the body after the empty line) and `<name>.html`.
- The load: for each fixed template, its text; then each entry of `dir` (`symlink_metadata`: a regular file only, else `File`), sorted by name; the name and the extension (`.txt` or `.html`) are checked; the size before the read; the read as UTF-8; the `.txt` split at the first `"\n\n"` after a first line that starts with `Subject: ` (else `File` "the first line is `Subject: …` and the second line is empty"). A syntax error is `Syntax` with the env name and the line of `minijinja`'s error. Each file whose name is a fixed name is rendered with the fixed sample (a render error is `Render` with the name). `MAX_TEMPLATE_FILES` counts the entries.
- The render: the values must be a JSON object (else `Render { fault: Other }`); `to_value`; the subject is rendered, then refused (`Subject`) when it holds a control character (also `\r`, `\n`, `\t`) or is empty or over `MAX_SUBJECT_BYTES`; the text and the HTML over `MAX_BODY_BYTES` are `TooLarge`; `minijinja`'s error kind maps to the fault (`OutOfFuel`, `UndefinedError` to `Undefined`, each other to `Other`). The text of `minijinja`'s error is never kept (ruling 6).
- `to_value`: ruling 4. An object becomes a `BTreeMap<String, Value>`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: The facts.** Add the two workspace lines and the crate (`lib.rs` with `pub mod templates;` and a crate doc comment; `templates.rs` with the names above, each body giving a wrong answer: `load` returns an empty `Templates`, `render` returns `NotFound`). Run `CARGO_HOME=$HOME/code/vendor/cargo cargo fetch` (it needs the network one time, fact F2; when the network is not there, stop and report). Write `tests/facts_1e3.rs` with one test for each of B3, B4 and B5 that prints and asserts what it finds (add `lettre` as a dev-dependency of the crate for B3 and B4). Run `cargo test -p ferrobase-mail --test facts_1e3 -- --nocapture`, answer B1 to B10 in the facts file (B6 to B10 by reading the code), and adjust the asserts to the answers. If an answer differs from the expectation of a later task, write which task it changes.

- [ ] **Step 2: Write the failing tests** `crates/ferrobase-mail/tests/templates.rs` (each makes a `tempfile::tempdir()` with the files of the case under `mail/`):
  - **T1 `text_and_subject`:** `welcome.txt` = `"Subject: Hi {{ name }}\n\nHello {{ name }}"`; `render("welcome", &json!({"name": "Ann"}))` is `Rendered { subject: "Hi Ann", text: "Hello Ann", html: None }`; `has("welcome")` is true and `is_fixed("welcome")` is false.
  - **T2 `html_is_escaped_and_text_is_not`:** with `welcome.html` = `"<p>{{ name }}</p>"` and the name `<b>&`: the HTML is `"<p>&lt;b&gt;&amp;</p>"` and the text is `"Hello <b>&"`.
  - **T3 `no_include_extends_import_block_or_macro`:** five cases, the body of `welcome.txt` is `{% include 'x' %}`, `{% extends 'x' %}`, `{% import 'x' as y %}`, `{% block b %}{% endblock %}`, `{% macro m() %}{% endmacro %}`: each `load` is `Err(TemplateError::Syntax { name, .. })` with `name == "welcome.txt"`.
  - **T4 `fuel_stops_a_loop`:** `{% for i in range(100000) %}{% for j in range(100000) %}x{% endfor %}{% endfor %}` gives `Render { fault: OutOfFuel }`; the twin `{% for i in range(3) %}x{% endfor %}` gives `"xxx"`.
  - **T5 `strict_undefined`:** `{{ nothere }}` gives `Render { fault: Undefined }`; the twin `{% if nothere is defined %}a{% else %}b{% endif %}` gives `"b"`.
  - **T6 `file_rules`:** each stops the load with `TemplateError::File` whose path ends with the file: `welcome.html` with no `welcome.txt`; `welcome.txt` whose first line is not `Subject: …`; `welcome.txt` with no empty second line; `notes.md`; `Bad.txt`; a `welcome.txt` of 64 KiB + 1 byte; a symbolic link `welcome.txt` to a good file; a directory `welcome.txt`. The twin: a missing `mail/` directory loads with the fixed templates only.
  - **T7 `a_fixed_template_is_replaced_and_checked`:** the fixed `Fixed { name: "reset", text: "Subject: R\n\n{{ link }}", sample: || json!({"link": "x"}) }`; with no file `render("reset", &json!({"link": "L"}))` gives the text `"L"` and `is_fixed("reset")`; with `reset.txt` = `"Subject: S\n\nnew {{ link }}"` it gives `"new L"`; with `reset.txt` = `"Subject: S\n\n{{ lnk }}"` the load is `Err(Render { name: "reset", fault: Undefined })`.
  - **T8 `subject_and_size_rules`:** a subject `{{ s }}` with the value `"a\r\nBcc: x@y.example"` gives `Render { fault: Subject }`, also with `"a\nb"`, `"a\tb"`, an empty text and 513 bytes; a text `{{ big }}` with a value of 1 MiB + 1 byte gives `TooLarge`.
  - **T9 `numbers_keep_their_value`:** `{{ n }} {{ f }} {{ big }} {{ neg }}` with `{"n": 5, "f": 1.5, "big": 18446744073709551615u64, "neg": -3}` gives `"5 1.5 18446744073709551615 -3"`.
  - **T10 `no_value_in_an_error`:** with the data `{"s": "marker-7f3a@b.example\r\n"}` for a subject template: the `Display` and the `Debug` of the error, and the `Debug` of `Templates` and of a `Rendered` of another call, do not contain `marker-7f3a`.

- [ ] **Step 3: Run** `cargo test -p ferrobase-mail --test templates` — Expected: FAIL on the assertions (the stub gives `NotFound`).

- [ ] **Step 4: Implement** `templates.rs` by the rules.

- [ ] **Step 5: Run** `cargo test -p ferrobase-mail` — Expected: PASS. Then the last commands of the Global Constraints.

- [ ] **Step 6: Commit** with the security checks in the body (T3: no include or loader; T4: fuel; T5: strict; T8: no line break in a subject, size; T10: no value in an error):

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-mail docs/plans/2026-12-13-services-1e-email-facts.md
git commit -m "mail: the crate ferrobase-mail and its templates"
```

### Task 2: The message builder **[Security]**

**Files:**
- Create: `crates/ferrobase-mail/src/message.rs`, `crates/ferrobase-mail/tests/message.rs`
- Modify: `crates/ferrobase-mail/src/lib.rs` (`pub mod message;`)

**Interfaces:**
- Consumes: Task 1; facts F10, F11, B3, B4.
- Produces:

```rust
// crates/ferrobase-mail/src/message.rs
/// The longest address (RFC 5321).
pub const MAX_ADDRESS_BYTES: usize = 254;

/// Why a message was not built. The text holds no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    #[error("an address is not one valid address")] Address,
    #[error("a name holds a character that a mail header cannot hold")] Name,
    #[error("the subject is not one line of 1 to 512 bytes")] Subject,
    #[error("the text or the HTML is over 1 MiB")] TooLarge,
    #[error("the message cannot be built")] Build,
}

/// One bare address (`user@domain`): no name, no list, no other text.
pub fn parse_address(text: &str) -> Result<lettre::Address, MessageError>;
/// A bare address, or `Name <user@domain>` (the form of `mail.from`).
pub fn parse_mailbox(text: &str) -> Result<lettre::message::Mailbox, MessageError>;

/// The From and the default Reply-To of each mail of a deployment.
#[derive(Clone)]
pub struct Sender { /* from: Mailbox, reply_to: Option<Address>, id_domain: String */ }   // Debug: the domain only
impl Sender {
    pub fn new(from: &str, reply_to: Option<&str>) -> Result<Sender, MessageError>;
    pub fn id_domain(&self) -> &str;
}

/// One mail to one address.
#[derive(Clone)]
pub struct OutgoingMail { pub to: lettre::Address, pub reply_to: Option<lettre::Address>, pub subject: String, pub text: String, pub html: Option<String> }   // Debug: no values

/// The message of `mail` from `sender`, with the Message-ID `<hex of id>@<id_domain>` (ruling 23).
pub fn build(sender: &Sender, mail: &OutgoingMail, id: [u8; 16]) -> Result<lettre::Message, MessageError>;
```

**Rules:**
- `parse_address`: 1 to `MAX_ADDRESS_BYTES` bytes, no character below `U+0020`, no `U+007F`, no whitespace, no `<`, `>`, `,`, `;`, `"`, `(`, `)`; then `lettre::Address::from_str` on the whole text (fact F10: never `Mailbox::from_str`).
- `parse_mailbox`: a text that ends with `>` and holds ` <` is `Name <address>`: the name is the text before ` <` with no control character, no `"`, `<`, `>`, 1 to 128 bytes (else `Name`); the address goes through `parse_address`. Each other text is a bare address. The result is `Mailbox::new(Some(name), address)` or `Mailbox::new(None, address)`.
- `build`: the subject is one line (no control character), 1 to 512 bytes, else `Subject`; the text and the HTML at most 1 MiB, else `TooLarge`. `Message::builder().from(sender.from).to(Mailbox::new(None, mail.to)).reply_to(mail.reply_to, else the sender's)`, `.subject`, `.message_id(Some(...))`, `.date_now()`, then `.body(text)` (`text/plain; charset=utf-8`) or `.multipart(MultiPart::alternative_plain_html(text, html))`. A `lettre` error is `Build`, with no text of it.
- The id domain is the domain of the From address.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-mail/tests/message.rs` (a sender `Sender::new("Acme <noreply@a.example>", None)`, the id `[0xab; 16]`; read `String::from_utf8(message.formatted())`):
  - **M1 `a_text_mail`:** the text holds `From: Acme <noreply@a.example>`, `To: ann@b.example`, `Subject: Hi`, `Message-ID: <abababababababababababababababab@a.example>`, the body `Hello`, and not `multipart`.
  - **M2 `a_mail_with_html`:** the text holds `multipart/alternative`, `text/plain`, `text/html` and both bodies.
  - **M3 `header_injection_is_refused`:** `parse_mailbox("Acme\r\nBcc: x@y.example <noreply@a.example>")` is `Err(Name)`; a subject of `"a\r\nBcc: x@y.example"`, `"a\nb"`, `"a\rb"`, `"a\0b"`, `"a\x7fb"` is `Err(Subject)` each; `parse_address("ann@b.example\r\nBcc: x@y.example")` is `Err(Address)`. The twin: the clean values build, and the formatted text has exactly one line that starts with `To:` and no line that starts with `Bcc:`.
  - **M4 `one_address_only`:** `parse_address` of `"a@b.example, c@d.example"`, `"a@b.example junk"`, `"Ann <a@b.example>"`, `"<a@b.example>"`, `""` and `"a@b.example;c@d.example"` is `Err(Address)` each; `parse_mailbox("a@b.example, c@d.example")` is `Err(Address)`.
  - **M5 `sizes`:** a text of 1 MiB + 1 byte is `Err(TooLarge)`; an HTML part of 1 MiB + 1 byte too; a subject of 513 bytes is `Err(Subject)`; an address of 255 bytes is `Err(Address)`.
  - **M6 `the_envelope_and_reply_to`:** `message.envelope().to()` is exactly `[ann@b.example]`; with no `reply_to` in the mail and `Sender::new(…, Some("help@a.example"))` the header is `Reply-To: help@a.example`; with `mail.reply_to` of `r@b.example` it is that one.
  - **M7 `errors_hold_no_value`:** the `Display` of each `MessageError` holds no `@`; the `Debug` of an `OutgoingMail` with the subject `marker-subj-91` and the address `marker91@b.example` holds neither marker.

- [ ] **Step 2: Add the names with bodies that refuse everything** (`Err(MessageError::Build)`), run `cargo test -p ferrobase-mail --test message` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-mail` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (M3: header injection; M4: one address, no text dropped; M5: sizes; M7: no value in an error):

```bash
git add crates/ferrobase-mail
git commit -m "mail: the message builder with checks of each header value"
```

### Task 3: The SMTP sink of `test-support`

**Files:**
- Create: `crates/ferrobase-mail/src/sink.rs`, `crates/ferrobase-mail/tests/sink.rs`
- Modify: `crates/ferrobase-mail/Cargo.toml` (feature `test-support = ["dep:tokio-rustls", "dep:rustls"]`; dev-dependencies `rcgen`, `rustls`, `tokio-rustls`, `rustls-pki-types`, and `ferrobase-mail` itself with `test-support`, as the binary does for itself), `crates/ferrobase-mail/src/lib.rs` (`#[cfg(feature = "test-support")] pub mod sink;`)

**Interfaces:**
- Consumes: facts F1, F5.
- Produces:

```rust
// crates/ferrobase-mail/src/sink.rs (feature `test-support`)
/// How the sink acts.
#[derive(Clone, Default)]
pub struct SinkOptions {
    /// The TLS config of STARTTLS (and of implicit TLS); `None`: no TLS.
    pub tls: Option<std::sync::Arc<rustls::ServerConfig>>,
    /// TLS from the first byte (port 465 style); needs `tls`.
    pub implicit_tls: bool,
    /// EHLO names STARTTLS (when `tls` is set and the session is plain).
    pub offer_starttls: bool,
    /// The one user and password that `AUTH PLAIN` and `AUTH LOGIN` take; `None`: EHLO names no AUTH.
    pub auth: Option<(String, String)>,
    /// The reply code to each `RCPT TO` (else 250).
    pub refuse_rcpt: Option<u16>,
    /// The reply code to the end of `DATA` (else 250).
    pub refuse_data: Option<u16>,
}
/// One message that the sink took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SunkMessage { pub from: String, pub to: Vec<String>, pub data: String, pub tls: bool, pub auth: Option<(String, String)> }
/// One step of a session, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SinkEvent { Connected, Ehlo, StartTls, Auth, MailFrom, RcptTo, Data, Quit, Closed }
pub struct SmtpSink { /* the listener task, the state, the gate */ }
impl SmtpSink {
    /// Binds `127.0.0.1:0` and serves until the drop.
    pub async fn start(options: SinkOptions) -> std::io::Result<SmtpSink>;
    pub fn port(&self) -> u16;
    pub fn messages(&self) -> Vec<SunkMessage>;
    pub fn events(&self) -> Vec<SinkEvent>;
    /// Ends when the sink has taken `count` messages.
    pub async fn messages_reach(&self, count: usize);
    /// From now on each session waits before it answers the end of `DATA`, until `release` (one session) or `open`.
    pub fn hold(&self);
    pub fn release(&self);
    pub fn open(&self);
    /// Ends when `count` sessions are open at one time; the most at one time so far.
    pub async fn sessions_reach(&self, count: usize);
    pub fn max_sessions(&self) -> usize;
}
```

**Rules:**
- The protocol: a greeting `220 sink`; `EHLO` gives `250-sink`, then `250-STARTTLS` (when offered and plain), `250-AUTH PLAIN LOGIN` (when `auth` is set), `250 8BITMIME`; `STARTTLS` gives `220` and the TLS handshake, then the session starts again (no AUTH or MAIL before a new EHLO); `AUTH PLAIN <base64>` and `AUTH LOGIN` (two `334` steps) give `235` or `535`; `MAIL FROM:<…>`, `RCPT TO:<…>` (or the refusal code), `DATA` gives `354`, the data ends at a line `.`, with dot-stuffing removed, then `250` (or the refusal code); `RSET`, `NOOP` give `250`; `QUIT` gives `221`. A line is at most 4096 bytes and a message at most 4 MiB (else `500` and the end of the session). A command out of order gives `503`.
- Counts and waits use a `tokio::sync::watch` or `Notify`: no wait in the sink or in a test has a time bound (the caller wraps a wait in `HANG_GUARD`).
- The sink is test code of the crate: it may use `expect` on its own state, never on a peer's input.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each wait is wrapped in `tokio::time::timeout(HANG_GUARD, …)` with a failure message (a local `HANG_GUARD` of 60 s in the test file, as in `crates/ferrobase-js/tests/support/mod.rs:19`).

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-mail/tests/sink.rs` (the client is `lettre`'s `AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")` with the sink port, fact F5; a message built with `ferrobase_mail::message::build`):
  - **K1 `a_plain_session`:** `Tls::None`, no auth: the send is `Ok` with code 250; `messages()` has one message with `from` `noreply@a.example`, `to` `["ann@b.example"]`, `tls: false`, and `data` that holds `Subject: Hi`; `events()` starts with `Connected, Ehlo` and holds `MailFrom, RcptTo, Data` in order.
  - **K2 `a_refusal_at_rcpt`:** `refuse_rcpt: Some(550)`: the send is an error with `is_permanent()` and the status `550`; `messages()` is empty.
  - **K3 `starttls_and_auth`:** a server certificate for `localhost` made with `rcgen` (a self-signed CA and a leaf, in the test), `offer_starttls: true`, `auth: Some(("u", "p"))`; the client `Tls::Required` with `TlsParameters::builder("localhost").certificate_store(CertificateStore::None).add_root_certificate(Certificate::from_der(ca))` and `Credentials::new("u", "p")`, host `localhost`: the message has `tls: true` and `auth: Some(("u", "p"))`; `events()` holds `StartTls` before `Auth`.
  - **K4 `hold_and_count`:** `hold()`; two sends start in tasks; `sessions_reach(2)` ends; `max_sessions()` is 2; `messages()` is empty; `open()`; both sends end `Ok`; `messages_reach(2)` ends.

- [ ] **Step 2: Add the sink with a `start` that binds and answers each line with `502`**, run `cargo test -p ferrobase-mail --features test-support --test sink` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-mail --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase-mail Cargo.lock
git commit -m "mail: an SMTP sink in the process for the tests"
```

### Task 4: The SMTP sender **[Security]**

**Files:**
- Create: `crates/ferrobase-mail/src/smtp.rs`, `crates/ferrobase/tests/mail_smtp.rs`
- Modify: `crates/ferrobase-mail/src/lib.rs` (`pub mod smtp;`), `crates/ferrobase-mail/Cargo.toml` (`rustls-pki-types`), `crates/ferrobase/Cargo.toml` (dev-dependency `ferrobase-mail` with `test-support`; dependency `ferrobase-mail`)

**Interfaces:**
- Consumes: Tasks 2 and 3; facts F5 to F9, F24, B6.
- Produces:

```rust
// crates/ferrobase-mail/src/smtp.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security { StartTls, Tls, None }
/// The roots that a server certificate must chain to.
#[derive(Clone)]
pub enum Roots { Webpki, Only(Vec<rustls_pki_types::CertificateDer<'static>>) }
#[derive(Clone)]
pub struct SmtpConfig {
    pub host: String, pub port: u16, pub security: Security, pub username: Option<String>,
    pub timeout: std::time::Duration, pub pool: usize, pub hello: String, pub roots: Roots,
}   // Debug: security, port, pool only
impl SmtpConfig {
    /// `none` only for a loopback host (ruling 11); `pool` 1 to 64; `host` and `hello` not empty and with no control character.
    pub fn check(&self) -> Result<(), String>;
}
/// `localhost`, an IPv4 literal in 127.0.0.0/8, or `::1` (also `[::1]`). No DNS lookup.
pub fn is_loopback_host(host: &str) -> bool;

/// Where the password comes from (ruling 12).
pub trait Credentials: Send + Sync {
    /// A number that changes when the password may have changed.
    fn generation(&self) -> u64;
    /// The password; blocking work (a read of the database). `Ok(None)`: no password is set.
    fn password(&self) -> Result<Option<zeroize::Zeroizing<String>>, SendError>;
}
/// Who sends (ruling 14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane { Auth, App }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delivered { pub code: u16 }
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("the SMTP server refused the mail ({code})")] Refused { code: u16 },
    #[error("the SMTP server deferred the mail ({code})")] Deferred { code: u16 },
    #[error("the TLS connection to the SMTP server failed")] Tls,
    #[error("the SMTP server cannot be reached")] Network,
    #[error("the SMTP server did not answer in time")] Timeout,
    #[error("the SMTP credentials are not set or were refused")] Credentials,
    #[error("the mail sender is stopped")] Closed,
}
impl SendError { pub fn code(&self) -> &'static str; pub fn smtp_code(&self) -> Option<u16>; }   // code(): refused, deferred, tls, network, timeout, credentials, closed

pub struct SmtpSender { /* config, credentials, runtime: Option<Runtime>, handle, connections, app, transport cache, waiting */ }
impl SmtpSender {
    /// Checks `config` and starts the runtime of the sender (ruling 15). No connection is made.
    pub fn start(config: SmtpConfig, credentials: std::sync::Arc<dyn Credentials>) -> Result<SmtpSender, String>;
    pub async fn send(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError>;
    /// As `send`, for a thread that is not an async worker (a worker of the mail queue).
    pub fn send_blocking(&self, lane: Lane, message: lettre::Message) -> Result<Delivered, SendError>;
    /// The count of the sends that wait for a permit now; a test waits on it with `wait_for`.
    pub fn waiting(&self) -> tokio::sync::watch::Receiver<usize>;
}
```

**Rules:**
- The transport (built on the sender's runtime): `builder_dangerous(host).port(port).timeout(Some(timeout)).hello_name(…)` with `ClientId::Ipv4`/`Ipv6` for an IP literal, else `ClientId::Domain(hello)`; `tls` by ruling 11 with `TlsParameters::builder(host)`, `set_min_tls_version(Tlsv12)`, `CertificateStore::Default` for `Roots::Webpki` (fact F6), `CertificateStore::None` and `add_root_certificate(Certificate::from_der(…))` for each root of `Roots::Only`, then `build_rustls()`; `credentials(Credentials::new(username, password))` when a username is set (no password: `Err(Credentials)` before any connection); `pool_config(PoolConfig::new().max_size(pool).min_idle(0).idle_timeout(60 s))`.
- The cache: `Mutex<Option<(u64, Arc<AsyncSmtpTransport<Tokio1Executor>>)>>`. At each send: `generation()`; when it differs, `password()` runs in `spawn_blocking` on the sender's runtime, a new transport is built and stored; the old `Arc` goes when its sends end.
- The permits (ruling 14): `Lane::App` takes a permit of `app` (`max(1, pool - 1)`), then one of `connections` (`pool`); `Lane::Auth` takes one of `connections` only. `waiting` counts the sends between the call and their last permit. The wait for the permits and the send together have the bound `timeout` (beyond the per-command timeout of `lettre`): over it, `Timeout`.
- The map of a `lettre` error (fact F8): `is_permanent()` with a status is `Refused { code }`; `is_transient()` with a status is `Deferred { code }`; `is_timeout()` is `Timeout`; `is_tls()` is `Tls`; a client error while `Tls::Required` waits for STARTTLS is `Tls`; an authentication failure (535) is `Credentials`; each other is `Network`. The code is the three digits of `Code` (`code.to_string().parse::<u16>()`).
- `send` spawns the work on the sender's runtime and awaits the join handle (a join error is `Closed`). `send_blocking` spawns it and waits on a `std::sync::mpsc::Receiver::recv` (a closed channel is `Closed`). `Drop` takes the runtime and calls `shutdown_background()`.
- Log lines: `debug` "a mail was sent" with `lane` and `code`; nothing else. No line of this module holds the host, an address, a subject or the password.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each wait in `HANG_GUARD`; the CA of each test is made in a temporary directory with `DevCa::load_or_create` (fact F24); the sink holds its port.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/mail_smtp.rs`. A helper `TestCredentials { generation: AtomicU64, password: Mutex<Option<String>>, reads: AtomicUsize }` implements `Credentials`. A helper `config(port, security, roots)` gives host `localhost`, username `u`, timeout 30 s, pool 2, hello `a.example`. A helper `message(subject)` builds a message to `ann@b.example` from `noreply@a.example` with Task 2.
  - **E1 `starttls_with_the_dev_ca`:** a `DevCa` in a temporary directory, the sink with `server_config(ca.server_certificate(&[ServerName::Dns("localhost")], now))`, `offer_starttls: true`, `auth: Some(("u", "pw-marker-e1"))`; `Roots::Only(vec![ca.cert_der().clone()])`, `Security::StartTls`: `send(Lane::Auth, …)` is `Ok(Delivered { code: 250 })`; the sunk message has `tls: true` and `auth: Some(("u", "pw-marker-e1"))`.
  - **E2 `another_ca_is_refused`:** as E1 with the roots of a second `DevCa`: `Err(SendError::Tls)`; `events()` holds no `Auth` and no `MailFrom`; `messages()` is empty.
  - **E3 `no_starttls_is_refused`:** as E1 with `offer_starttls: false`: `Err(SendError::Tls)`; no `Auth`, no `MailFrom`. (The twin is E1.)
  - **E4 `another_host_name_is_refused`:** a certificate for `other.example` only (the name is within the CA's constraints; if `NotPermitted`, use a `ServerName::Ip` of `127.0.0.2`): `Err(SendError::Tls)`; no `Auth`.
  - **E5 `implicit_tls`:** the sink with `implicit_tls: true`, `Security::Tls`: `Ok`, `tls: true`.
  - **E6 `none_only_for_a_loopback_host`:** `is_loopback_host` is true for `localhost`, `127.0.0.1`, `127.1.2.3`, `::1`, `[::1]` and false for `mail.example`, `127.0.0.1.example`, `10.0.0.1`, `localhost.example`, `""`; `SmtpConfig::check` with `Security::None` and host `mail.example` is an error that names `mail.smtp.security`; with `127.0.0.1` it is `Ok`, and a plain send to the sink at `127.0.0.1` with no auth is `Ok` with `tls: false`.
  - **E7 `refusals_keep_the_code`:** `refuse_rcpt: Some(550)` gives `Err(Refused { code: 550 })` whose `Display` is `"the SMTP server refused the mail (550)"`; `refuse_data: Some(451)` gives `Err(Deferred { code: 451 })`; the sink `auth` of `("u", "other")` gives `Err(Credentials)`.
  - **E8 `a_new_password_is_read_once`:** generation 1, password `pw-a`: two sends; the sink saw `pw-a` two times; `reads` is 1. Set generation 2 and `pw-b`: two sends; the last two messages have `pw-b`; `reads` is 2.
  - **E9 `connections_are_bounded`:** pool 2; `sink.hold()`; three `Lane::Auth` sends in tasks; `sessions_reach(2)` ends, then `sender.waiting().wait_for(|n| *n == 1)` ends; `max_sessions()` is 2; `sink.open()`; all three end `Ok`; `max_sessions()` is still 2.
  - **E10 `app_mail_leaves_a_connection_for_auth`:** pool 2; `hold()`; two `Lane::App` sends: one session opens and one send waits (`sessions_reach(1)`, then `waiting().wait_for(|n| *n == 1)`); a `Lane::Auth` send opens the second session (`sessions_reach(2)`); `open()`; all end `Ok`.
  - **E11 `send_blocking_off_and_on_a_blocking_thread`:** `send_blocking` from a `std::thread::spawn` thread is `Ok`; from `tokio::task::spawn_blocking` is `Ok`.
  - **E12 `no_secret_or_address_in_the_logs`:** with `ferrobase_testlog::Capturing::start()` around E1 and E7 again (subject `subj-marker-e12`): no captured event or field holds `pw-marker-e1`, `ann@b.example`, `subj-marker-e12` or `localhost`. With the username `user-marker-e12`, the `Debug` of the `SmtpConfig` and of the sender holds neither `user-marker-e12` nor `pw-marker-e1`.
  - **E13 `a_username_with_no_password`:** `password()` gives `Ok(None)`: `Err(Credentials)` and the sink saw no `Connected`.

- [ ] **Step 2: Add the names; `send` gives `Err(SendError::Closed)`**, run `cargo test -p ferrobase --features test-support --test mail_smtp` — Expected: FAIL on the assertions (E6's `is_loopback_host` part may pass; it holds the rule).

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test mail_smtp` and `cargo test -p ferrobase-mail --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (E2, E3, E4: TLS and certificate checks; E6: `none` only on loopback; E8: the secret change; E9, E10: bounded connections; E12: no secret or address in logs; E13: no plain send with a missing password):

```bash
git add crates/ferrobase-mail crates/ferrobase Cargo.lock
git commit -m "mail: the SMTP sender with required TLS and bounded connections"
```

## Stage B: auth and the keys

### Task 5: Templates and HTML for the mail of auth

**Files:**
- Create: `crates/ferrobase-auth/src/mail_templates/{reset,verify,email_change,email_change_notice,email_in_use,email_changed,invite,password_changed,recovery_used,mfa_reset,impersonation_notice,otp}.txt`, `crates/ferrobase-auth/tests/mail_templates.rs`
- Modify: `crates/ferrobase-auth/Cargo.toml` (`ferrobase-mail`), `crates/ferrobase-auth/src/mail.rs`, `crates/ferrobase-auth/src/service.rs` (`AuthParts::templates`, `Auth::render_mail`), `crates/ferrobase-auth/src/{invite.rs,otp.rs,impersonation.rs,account.rs,mfa.rs,ops.rs,stepup.rs}` (the call sites of fact F16), `crates/ferrobase-auth/src/test_support.rs` (`SettingsPatch::mail_dir`, the `AuthParts` literal), `crates/ferrobase/src/backend.rs` and `crates/ferrobase/src/auth_command.rs` (the `AuthParts` literals with `Templates::load(None, AUTH_TEMPLATES)`; Task 7 gives `backend.rs` the app's templates)

**Interfaces:**
- Consumes: Task 1; facts F14 to F18, B8.
- Produces:

```rust
// crates/ferrobase-auth/src/mail.rs
pub enum MailKind { /* the 12 of 1c */ App }   // serde "app"
impl MailKind { pub fn name(self) -> &'static str; }   // the serde name: "reset", "email_change", …, "app"
/// The default templates of the kinds of auth (ruling 8), with their sample values.
pub const AUTH_TEMPLATES: &[ferrobase_mail::templates::Fixed];
/// The values of a template of auth (ruling 8). `Debug` prints no value.
#[derive(Clone, Default)]
pub struct MailValues { pub link: Option<String>, pub token: Option<String>, pub code: Option<String>, pub minutes: Option<i64>, pub user_name: Option<String>, pub actor: Option<String>, pub at: Option<String> }
impl MailValues { pub fn json(&self, issuer: &str) -> serde_json::Value; }   // {issuer, link, token, code, minutes, user: {name}, actor, at}; none as null
#[derive(Clone, Serialize)]
pub struct Mail {
    pub to: String, pub kind: MailKind, pub subject: String, pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub html: Option<String>,
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub reply_to: Option<String>,
}   // Debug: kind only
// crates/ferrobase-auth/src/service.rs
pub struct AuthParts { /* …, */ pub templates: std::sync::Arc<ferrobase_mail::templates::Templates> }
impl Auth {
    /// The mail of `kind` to `to`, rendered from the templates; `None` (with one warn and the event `mail.failed`) when
    /// the render fails.
    pub(crate) fn render_mail(&self, kind: MailKind, to: &str, values: MailValues, link: Option<String>) -> Option<Mail>;
}
```

**Rules:**
- Each default template is the text of `text_for` (and of `impersonation_notice`) of 1c in template form: the subject line, an empty line, the text, where `{issuer}` is `{{ issuer }}` and `{link_or_token}` is `{% if link is not none %}{{ link }}{% else %}{{ token }}{% endif %}` (for `otp`: `{{ code }}`; for `impersonation_notice`: `{{ actor }}` and `{{ at }}`). `include_str!` them into `AUTH_TEMPLATES`. Each sample sets every value of ruling 8 to a text (`minutes` 30).
- `text_for` and `impersonation_notice` are removed. `token_mail(kind, to, name: Option<&str>, issued)`, `notice_mail(kind, to, name: Option<&str>)` call `render_mail` with `MailValues { link, token, minutes: (expires_at - now).div_ceil(60 000), user_name, .. }`; `otp.rs` gives `code` and `minutes` (`settings.otp_minutes`); `impersonation.rs` gives `actor` and `at` (the UTC minute text of 1c, `utc_minute`, which stays). Each call site gives the name of the user that it has (fact B8); a site with only a user id reads `users.name` by the id with a bound value. A mail that `render_mail` refuses is not sent.
- `TestAuth` uses `Templates::load(patch.mail_dir.as_deref(), AUTH_TEMPLATES)`; `SettingsPatch::mail_dir(self, &Path) -> Self` sets it.
- The capture line of a default mail of auth is unchanged (fact F18: `client/tests/auth-server.ts` reads it).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/mail_templates.rs`:
  - **A1 `the_defaults_keep_the_texts_of_1c`:** before any change, copy into the test the subject and text that `text_for(kind, "Acme", "https://a.example/r?t=T")` gives today for each of the 12 kinds (and `impersonation_notice("Acme", "Bob", 0)`) as literals. For `otp` the literal is `text_for(MailKind::Otp, "Acme", "123456")`. The test renders each default through `Templates::load(None, AUTH_TEMPLATES)` and `MailValues { link: Some("https://a.example/r?t=T"), token: Some("T"), .. }` (for `otp`: `code: Some("123456")`; for `impersonation_notice`: `actor: Some("Bob")`, `at: Some("1970-01-01 00:00 UTC")`) with the issuer `Acme`, and asserts that subject and text equal the literals and `html` is `None`. A second case renders a token kind with `link: None`: the text holds the token `T` where the link was.
  - **A2 `an_app_template_with_html`:** a `TestAuth` with `mail_dir` holding `reset.txt` = `"Subject: Reset at {{ issuer }}\n\nHi {{ user.name }}, use {{ link }} within {{ minutes }} minutes"` and `reset.html` = `"<p>Hi {{ user.name }}</p>"`; a user with the name `<b>Ann</b>` and a link template asks a reset (the request of `mail_flows.rs`); after `mails_settled`, the captured mail has the subject `Reset at <issuer of the test>`, a text that holds `Hi <b>Ann</b>` and `within 30 minutes`, and `html` `Some("<p>Hi &lt;b&gt;Ann&lt;/b&gt;</p>")`.
  - **A3 `an_unknown_value_stops_the_load`:** `Templates::load(Some(dir), AUTH_TEMPLATES)` with `otp.txt` = `"Subject: x\n\n{{ secret }}"` is `Err(Render { name: "otp", fault: Undefined })`.
  - **A4 `the_capture_line_and_debug`:** the JSON of a default `Mail` has no key `html` and no key `reply_to`; `format!("{mail:?}")` of a reset mail does not hold `Reset your password` and holds `Reset`.
  - **A5 `the_kind_app`:** `serde_json::to_value(MailKind::App)` is `"app"`, and `MailKind::App.name()` is `"app"`.

- [ ] **Step 2: Add `AUTH_TEMPLATES` empty, `MailKind::App`, the new fields, `render_mail` that gives `None`**, run `cargo test -p ferrobase-auth --features test-support --test mail_templates` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules, and change the three `AuthParts` literals (fact F17).

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --features test-support --test mail_templates --test mail_flows --test otp --test invite --test impersonation --test sessions`, `cargo test -p ferrobase --features test-support --test auth_cli`, `cargo build -p ferrobase` — Expected: PASS. A red test of fact F18 is fixed at its root (a default template that differs from 1c), not by a change of the test.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase-auth crates/ferrobase Cargo.lock
git commit -m "auth: the mails of auth come from templates that the app can replace"
```

### Task 6: The keys `mail.*` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/mail_settings.rs`
- Modify: `crates/ferrobase/src/serve_settings.rs` (`registry_with`, `dev_registry`), `crates/ferrobase/src/config_command.rs` (resolve `MailSettings` beside `FileSettings`, fact F21), `crates/ferrobase/src/lib.rs` (`pub mod mail_settings;`, `Settings::mail`), `crates/ferrobase/src/main.rs` (the resolve for `serve`, the `Settings` literals), `crates/ferrobase/src/test_server.rs` (the `Settings` literal), `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs,config_secret_cli.rs}`

**Interfaces:**
- Consumes: Tasks 2 and 4; facts F19 to F21, F23.
- Produces:

```rust
// crates/ferrobase/src/mail_settings.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailTransport { Capture, Smtp }
#[derive(Clone, PartialEq, Eq)]
pub struct MailSettings {
    pub transport: MailTransport, pub from: Option<String>, pub reply_to: Option<String>, pub host: Option<String>,
    pub port: u16, pub security: ferrobase_mail::smtp::Security, pub username: Option<String>,
    pub timeout_seconds: u64, pub pool: usize, pub sends_per_minute: u32,
}   // Debug: transport, port, security, timeout_seconds, pool, sends_per_minute only
impl Default for MailSettings { /* Capture, None, None, None, 587, StartTls, None, 30, 2, 60 */ }
impl MailSettings {
    /// `mail.transport`, `mail.from`, `mail.replyTo`, `mail.smtp.host`, `mail.smtp.port`, `mail.smtp.security`,
    /// `mail.smtp.username`, `mail.smtp.timeoutSeconds`, `mail.smtp.pool`, `mail.sendsPerMinute` (Place::Deployment),
    /// and `mail.smtp.password` (Place::Secret).
    pub const KEYS: &'static [ferrobase_config::KeySpec];
    pub fn resolve(layers: &ferrobase_config::Layers, registry: &ferrobase_config::Registry) -> anyhow::Result<MailSettings>;
    /// The config of the sender; `hello` is the host of the public URL.
    pub fn smtp_config(&self, hello: &str) -> anyhow::Result<ferrobase_mail::smtp::SmtpConfig>;
}
```

**Rules:**
- Values: `transport` `capture` or `smtp`; `security` `starttls`, `tls` or `none`; `port` 1 to 65 535, default 465 for `tls` and 587 for the others (ruling 11); `timeoutSeconds` 1 to 300; `pool` 1 to 64; `sendsPerMinute` 1 to 10 000; `from` passes `parse_mailbox`; `replyTo` passes `parse_address`; `host` 1 to 253 bytes with no whitespace, control character or `/`; `username` 1 to 255 bytes with no control character. `smtp` needs `from` and `host`. `none` needs `is_loopback_host(host)`. A refusal names the key and its source (`Source::describe`) and the rule; it never holds the value of `from`, `replyTo`, `host` or `username`.
- `registry_with` chains `MailSettings::KEYS`; `dev_registry` ignores their env names (as for `FileSettings::KEYS`); `dev` uses `MailSettings::default()` (ruling 10). `serve` and `config show` resolve them; `Settings` gets `pub mail: MailSettings` (default in `dev`, `test-server` and the literals of fact F23).
- `smtp_config`: the values with `Roots::Webpki` and `hello`; `capture` is an error ("the mail transport is capture").

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: Write the failing tests.** In `crates/ferrobase/tests/serve_settings.rs`:

```rust
#[test]
fn s9_the_keys_of_mail() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(
        dir.path(),
        "[mail]\ntransport = \"smtp\"\nfrom = \"Acme <noreply@a.example>\"\n[mail.smtp]\nhost = \"smtp.a.example\"\nsecurity = \"tls\"\npool = 3\n",
    );
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.check(&registry).unwrap();
    let mail = ferrobase::mail_settings::MailSettings::resolve(&layers, &registry).unwrap();
    assert_eq!(mail.transport, ferrobase::mail_settings::MailTransport::Smtp);
    assert_eq!((mail.port, mail.pool, mail.timeout_seconds, mail.sends_per_minute), (465, 3, 30, 60));
    let smtp = mail.smtp_config("a.example").unwrap();
    assert_eq!(smtp.host, "smtp.a.example");
    assert!(!format!("{mail:?}").contains("noreply"), "Debug holds no address");
}
```

  and **s10 `mail_refusals`**: each of these files stops `resolve` with a message that holds the key and `ferrobase.toml` and does not hold the marker `mk-77`: `transport = "smtp"` with no `from` (`mail.from`); `transport = "smtp"`, `from` set, no host (`mail.smtp.host`); `[mail.smtp] host = "mk-77.example"` with `security = "none"` (`mail.smtp.security`); `security = "ssl"`; `port = 0`; `pool = 65`; `from = "mk-77 \r\n<a@b.example>"` (`mail.from`); `replyTo = "mk-77@b.example, c@d.example"` (`mail.replyTo`). The twin: `host = "127.0.0.1"` with `security = "none"` resolves, with port 587. A file with `[mail.smtp] password = "mk-77"` stops `serve_settings::check` with the 1c refusal (it names `mail.smtp.password`, `FERROBASE_MAIL_SMTP_PASSWORD` and `ferrobase config secret set`) and not `mk-77`. And `dev_registry()` with the env `FERROBASE_MAIL_SMTP_HOST` passes `check`.
  Change `s3_the_registry_holds_each_flag_of_serve_once` to `keys.len() == 44 + 26 + 8 + 9 + 5 + 11`, with `assert_eq!(keys.iter().filter(|key| key.starts_with("mail.")).count(), 11)` and `assert_eq!(registry.secret_keys().collect::<Vec<_>>(), vec!["mail.smtp.password"])` in place of the count 0 (its message: "the shipped registry has the one secret key of mail").
  In `crates/ferrobase/tests/config_cli.rs`: `x1` counts 102 lines with ` = ` (92 and the ten keys of mail that are not secret) and holds the line `mail.smtp.password: not set`; a new **x5 `the_password_of_mail_is_named_never_shown`**: `show` with the env `FERROBASE_MAIL_SMTP_PASSWORD=mk-pw-5` prints `mail.smtp.password: secret  # FERROBASE_MAIL_SMTP_PASSWORD of the process environment`, its stdout and stderr hold no `mk-pw-5`, and the data directory holds no file after it (`x4` keeps its assertion that `show` makes no file).
  In `crates/ferrobase/tests/config_secret_cli.rs`, **X7 `the_shipped_binary_stores_the_password_of_mail`**: `ferrobase config secret set mail.smtp.password --value-stdin --public-url <URL> --json` on a new data directory exits 0; `list` shows the key with the source `database`; no output holds the value. `the_shipped_binary_has_no_test_key` stays green.

- [ ] **Step 2: Add `MailSettings` with `KEYS` empty and `resolve` that gives the default**, run `cargo test -p ferrobase --test serve_settings --test config_cli --test config_secret_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --test serve_settings --test config_cli --test config_secret_cli --test serve` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (s10: `none` only on loopback, a secret in the file refused, no value in a message; x5 and X7: the password is never shown):

```bash
git add crates/ferrobase
git commit -m "ferrobase: the keys of mail"
```

## Stage C: the service

### Task 7: The mail service in `serve` and `dev`, and the build check **[Security]**

**Files:**
- Create: `crates/ferrobase/src/mail_service.rs`, `crates/ferrobase/tests/mail_serve.rs`
- Modify: `crates/ferrobase/src/backend.rs` (`BackendInputs::templates`; `finish_backend` takes `&MailSettings`; `open_auth` takes the mailer and the templates; `Backend::mail`; the start warnings), `crates/ferrobase/src/lib.rs` (`pub mod mail_service;`; `serve` passes `&settings.mail`; the warning of ruling 21), `crates/ferrobase/src/main.rs` (if it calls `finish_backend` or builds `Settings`), `crates/ferrobase/src/build_command.rs` (the check of `<app>/mail/`), `crates/ferrobase/src/dev/session.rs` (the mail files in `read` by fact B9), `crates/ferrobase-auth/src/test_support.rs` (`TestAuth::start_with_mailer`)

**Interfaces:**
- Consumes: Tasks 1 to 6; facts F15, F20, F20a, F22, F23, B9, B10.
- Produces:

```rust
// crates/ferrobase/src/mail_service.rs
/// The password of mail from the secrets of the auth service (ruling 12). It is bound to the service after the open.
pub struct AuthCredentials { /* key: &'static str, auth: OnceLock<Weak<Auth>> */ }
impl AuthCredentials {
    pub fn new(key: &'static str) -> std::sync::Arc<AuthCredentials>;     // the server gives "mail.smtp.password"
    pub fn bind(&self, auth: &std::sync::Arc<ferrobase_auth::Auth>);
}
impl ferrobase_mail::smtp::Credentials for AuthCredentials { /* generation: *auth.secrets().changes().borrow(), or 0 when unbound; password: Secrets::get */ }

/// The mail of one backend (ruling 10).
pub struct MailService { /* transport: Capture(Arc<CaptureMailer>) | Smtp(Arc<SmtpSender>), sender: Option<Sender>, templates, settings */ }
impl MailService {
    /// `clock` is the clock of the database: the window of `mail.sendsPerMinute` (Task 9) runs on it.
    pub fn open(
        settings: &MailSettings,
        data: &std::path::Path,
        templates: std::sync::Arc<Templates>,
        hello: &str,
        credentials: std::sync::Arc<AuthCredentials>,
        clock: std::sync::Arc<dyn ferrobase_data::Clock>,
    ) -> anyhow::Result<std::sync::Arc<MailService>>;
    /// The `Mailer` of auth.
    pub fn mailer(self: &std::sync::Arc<Self>) -> std::sync::Arc<dyn ferrobase_auth::mail::Mailer>;
}
// crates/ferrobase-auth/src/test_support.rs
impl TestAuth { pub async fn start_with_mailer(patch: SettingsPatch, mailer: Arc<dyn Mailer>) -> TestAuth; }
```

**Rules:**
- `BackendInputs::load` and `of_build` load `Templates::load(Some(&app.dir.join("mail")), AUTH_TEMPLATES)`; an error stops the start before the database opens, with the message of `TemplateError` (it names the file and the line). `ferrobase build` runs the same load after its build and fails with that message (ruling 5); its output does not change, so no recorded build id changes (fact F31).
- `finish_backend(opened, inputs, auth, file_settings, mail_settings)`: before `open_auth`, `MailService::open` (synchronous: it opens the capture file or starts the sender; never in `spawn_blocking`); `hello` is `auth.settings.public_url.host_str()`; `clock` is `database.clock()`. `open_auth` puts `service.mailer()` and the templates into `AuthParts`; then `credentials.bind(&service)`. `Backend` gets `pub mail: Arc<MailService>`.
- The `Mailer` of the service (on a worker of the mail queue, fact F15): `capture` → `CaptureMailer::send`; `smtp` → `OutgoingMail` from the `Mail` (the `to` through `parse_address`, the `reply_to` of the mail, else of the settings), `build` with 16 bytes of `getrandom`, `send_blocking(Lane::Auth, …)`. An error is `MailError(error.to_string())`: the fixed text of `SendError` or `MessageError` (no address); 1c's `deliver` logs it with the kind and writes `mail.failed`.
- The warnings at each start of `serve` (not `dev`): ruling 21 (capture and a public host that is not loopback); ruling 13 (a username with no password: `Secrets::get` of the key gives none, read once at the start, synchronous).
- `dev` passes `MailSettings::default()`; the mail files go into `read` when fact B9 says that `read` restarts the backend.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a child process is waited for on its ready line and its exit, with `HANG_GUARD` on the failure path; the sink holds its port while the child uses it.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/mail_serve.rs` (read `crates/ferrobase/tests/serve.rs` for the start of `serve` on a fixture app, and the command of fact B10):
  - **V1 `serve_sends_the_mail_of_auth_over_smtp`:** a sink with `auth: Some(("u", "pw-marker-v1"))`, no TLS; `serve` with the env `FERROBASE_MAIL_TRANSPORT=smtp`, `FERROBASE_MAIL_FROM=Acme <noreply@a.example>`, `FERROBASE_MAIL_SMTP_HOST=127.0.0.1`, `FERROBASE_MAIL_SMTP_PORT=<sink port>`, `FERROBASE_MAIL_SMTP_SECURITY=none`, `FERROBASE_MAIL_SMTP_USERNAME=u`, `FERROBASE_MAIL_SMTP_PASSWORD=pw-marker-v1`; the mail of auth by the command of fact B10; `messages_reach(1)`; the message is to the user's address, from `noreply@a.example`, `auth: Some(("u", "pw-marker-v1"))`; the stderr of `serve` holds neither `pw-marker-v1` nor the user's address; `<data>/captured-mail.jsonl` does not exist.
  - **V2 `capture_on_a_public_host_warns`:** `serve` with the default transport and the public URL `https://a.example`: the stderr holds `mail.transport is capture`. The twin: with the public URL `http://localhost:<port>` it does not (the 1c warning "mail is captured" is in both).
  - **V3 `a_bad_template_stops_serve_and_build`:** the fixture app with `mail/welcome.txt` = `"Hello"` (no subject line): `serve` exits 1 with `mail/welcome.txt` in its stderr, and `ferrobase build` of the app exits 1 with the same path. The twin: with `"Subject: Hi\n\nHello"` both start or build.
  - **V4 `a_refusal_is_one_warning_and_mail_failed`:** in the process: a sink with `refuse_rcpt: Some(550)`; a `MailService` for `smtp` to the sink (`none`, `127.0.0.1`, no username); `TestAuth::start_with_mailer(SettingsPatch::default(), service.mailer())`; inside `ferrobase_testlog::Capturing`: `auth.send_test_mail("ann@b.example")` and `mails_settled`; `_auth_events` has one `mail.failed` with `{"kind": "password_changed"}`; the captured events hold exactly one warn `a mail was not sent` whose fields hold `550` and `password_changed`; no event holds `ann@b.example`.
  - **V5 `a_secret_change_reaches_the_next_send`:** in the process: a `TestAuth`; `AuthCredentials::new("probe.secret")` bound to it (fact F20a); a sink with `auth: Some(("u", "pw-1"))`; a `MailService` for `smtp` with the username `u`; `secrets().set(…, "probe.secret", "pw-1")`; one mail through the service's `Mailer` on a `std::thread`: the sink saw `pw-1`. Then the sink is started again with `("u", "pw-2")`, a new service to it (same credentials), `secrets().set(…, "pw-2")`, one mail: the sink saw `pw-2`. The twin: a mail with no `set` after the first service's start keeps `pw-1`.
  - **V6 `dev_captures`:** in `crates/ferrobase/tests/dev_backend.rs` (it starts a `DevSession` in the process; read it first): a mail of auth of the dev session lands in `<data>/captured-mail.jsonl`, also with `FERROBASE_MAIL_TRANSPORT=smtp` in the environment of the test.

- [ ] **Step 2: Add `MailService` and `AuthCredentials` whose mailer refuses each mail**, wire them, run `cargo test -p ferrobase --features test-support --test mail_serve --test dev_backend` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test mail_serve --test serve --test dev_backend --test build_command --test files_serve --test auth_cli` and `cargo test -p ferrobase-auth --features test-support --test mail_flows` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (V1: no secret or address in the log of `serve`; V4: one warning with the kind and code only; V5: a secret change has effect with no restart; V3: a bad template stops the start):

```bash
git add crates/ferrobase crates/ferrobase-auth
git commit -m "ferrobase: serve sends mail over SMTP; dev captures it"
```

## Stage D: server code

### Task 8: The primitive `mail` of server code **[Security]**

**Files:**
- Create: `crates/ferrobase-js/src/mail.rs`, `crates/ferrobase-js/src/web/mail.js`, `crates/ferrobase-js/tests/mail.rs`
- Modify: `crates/ferrobase-js/src/side.rs` (`SideKind::MailSend` `mail.send`, `waits_on_a_peer` true, `SideContext::mail`, the arm of `Side::start`), `crates/ferrobase-js/src/shared.rs` (`side_context`; `attached_services` gives a struct with the clock, the files and the mail), `crates/ferrobase-js/src/pool.rs` (`attach_mail`, `mail()`), `crates/ferrobase-js/src/web.rs` (`web/mail.js` after `web/files.js` in both lists), `crates/ferrobase-js/src/server_module.js` (`export const mail`), `crates/ferrobase-js/src/lib.rs` (`pub mod mail;`), `crates/ferrobase-js/tests/load.rs` (15 exports), `crates/ferrobase-js/tests/quickjs_facts.rs` (the stub `globalThis.mailSend = () => {}`), `client/src/server.d.ts`

**Interfaces:**
- Consumes: facts F26 to F30, B7.
- Produces:

```rust
// crates/ferrobase-js/src/mail.rs
/// What a mail of server code holds (ruling 18). `Debug` prints the kind of content only.
#[derive(Clone, PartialEq)]
pub enum AppMailContent { Given { subject: String, text: String, html: Option<String> }, Template { name: String, data: serde_json::Value } }
#[derive(Clone, PartialEq)]
pub struct AppMailRequest { pub to: String, pub reply_to: Option<String>, pub content: AppMailContent }   // Debug: no address
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMailSent { pub transport: &'static str, pub code: Option<u16> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMailRefusal { pub code: &'static str, pub message: String }
pub type AppMailFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<AppMailSent, AppMailRefusal>> + Send + 'static>>;
/// The mail service of server code; the binary gives it (`MailService`).
pub trait AppMail: Send + Sync { fn send(&self, request: AppMailRequest) -> AppMailFuture; }
// crates/ferrobase-js/src/pool.rs
impl Pool { pub fn attach_mail(&self, mail: std::sync::Arc<dyn AppMail>); }
```

```js
// server_module.js
export const mail = ObjectFreeze({ send: mailSend })
```

```ts
// client/src/server.d.ts
    /** The answer of `mail.send`. */
    export interface MailSent { readonly transport: 'smtp' | 'capture'; readonly code: number | null }
    export const mail: {
        /** Sends one mail to one address (`to`), from `mail.from` of the server. … */
        send(options: {
            readonly to: string
            readonly replyTo?: string
            readonly subject?: string
            readonly text?: string
            readonly html?: string
            readonly template?: string
            readonly data?: Record<string, unknown>
        }): Promise<MailSent>
    }
```

**Rules:**
- JS (`web/mail.js`, the form of fact F29): `mailSend(options)` runs `checkTimers('mail.send')` first, then an async function. `options` is a plain object (else `TypeError`); each option is an own data property (`ownOption`); `to`, `replyTo`, `subject`, `text`, `html`, `template` are well-formed strings or absent; `to` is required; either `template` or both `subject` and `text`; `html` only with `subject`; `data` only with `template`, a plain object, sent as `JSONStringify(safeCopy(data, 0, 'data'))`. The request is `sideRequest('mail.send', newSideHandle(), { to, replyTo, subject, text, html, template, data })` with null for an absent field (all primitives). If fact B7 says that the request text cannot hold 2.1 MiB, `text` and `html` go as bytes of `native.requestBytes` (fact B7 names the form). The answer `{ transport, code }` is returned as a new plain object; an `error` is thrown as its `FerrobaseError`.
- Rust (`mail.rs`): with no `AppMail` attached, `unavailable_here` ("mail needs a server"). It reads each field again and trusts none: `to` 1 to 254 bytes; `replyTo` null or 1 to 254 bytes; the one-of rule; a template name `[a-z][a-z0-9_-]{0,63}`; `data` JSON text at most 64 KiB that parses to an object; `subject` at most 512 bytes; `text` and `html` at most 1 MiB; else `invalid_request` with a message that names the field and holds no value. The work is `context.mail.send(request)`; the answer is `{"transport":…,"code":…}` or `error_message(code, message)`.
- `SideKind::MailSend.waits_on_a_peer()` is true (the writer scope refuses it). No field value goes into a log line.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; the pool has a held timer.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-js/tests/mail.rs` (the form of `tests/files.rs`; a `RecordingMail` implements `AppMail`: it keeps each request in a `Mutex<Vec<_>>` and answers from a queue of results, default `Ok(AppMailSent { transport: "smtp", code: Some(250) })`):
  - **J1 `send_given`:** a job `return await mail.send({ to: 'ann@b.example', subject: 'Hi', text: 'Hello', html: '<p>x</p>', replyTo: 'r@b.example' })` returns `{"transport": "smtp", "code": 250}`; the recorded request is that one with `AppMailContent::Given`.
  - **J2 `send_a_template`:** `mail.send({ to: 'ann@b.example', template: 'welcome', data: { name: 'Ann', n: [1, 2] } })`: the recorded content is `Template { name: "welcome", data: json!({"name": "Ann", "n": [1, 2]}) }`.
  - **J3 `the_checks`:** each throws a `TypeError` and records nothing: no `to`; `to: 5`; `template` and `subject`; `subject` with no `text`; `html` with `template`; `data` with `subject`; `data: [1]`; `options` that is `null`. Each throws a `FerrobaseError` with the code `invalid_request` from Rust: `template: 'Bad Name'`; a subject of 513 bytes; `to` of 255 bytes.
  - **J4 `a_refusal_passes_its_code`:** the recorder answers `Err(AppMailRefusal { code: "mail_refused", message: "the SMTP server refused the mail (550)" })`: the job's catch sees `e.code === 'mail_refused'` and the message.
  - **J5 `not_in_a_transaction_a_hook_or_the_load`:** `db.transaction(async () => mail.send({…}))` throws `unavailable_here`; a `before` hook that calls `mail.send` gives `unavailable_here`; a module that calls `mail.send` at its load fails with `unavailable_here`; the recorder has no request.
  - **J6 `the_request_has_no_prototype`:** the job sets `Object.prototype.toJSON = () => ({ op: 'mail.send', h: 1, to: 'evil@x.example' })` and `Array.prototype.toJSON = () => 'x'` before `mail.send({ to: 'ann@b.example', template: 'welcome', data: { list: [1] } })`: the recorded `to` is `ann@b.example` and the data is `{"list": [1]}` (the twin: without the change the result is the same).
  - **J7 `no_mail_service`:** a pool with no `attach_mail`: `mail.send({…})` throws `unavailable_here`.
  In `tests/load.rs`, the count of declared exports is 15; in `tests/quickjs_facts.rs` the stub line also sets `globalThis.mailSend`.

- [ ] **Step 2: Add the kind that answers `unavailable_here` and the JS export that calls it**, run `cargo test -p ferrobase-js --features test-support --test mail` — Expected: FAIL on the assertions (J5 and J7 pass; they hold the rules).

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test mail --test files --test fetch --test side_requests --test load --test quickjs_facts`, `cargo test -p ferrobase-js --lib`, `pnpm --dir client typecheck`, `pnpm --dir client exec vitest run tests/server-types.test.ts`, and the test targets of `crates/ferrobase-build/tests/` that read `fixture-routes-build-id.txt` and `fixture-native-bundle-ids.txt` (find them with `grep -l` for the two file names): a `.d.ts` change must leave both ids as they are; if one changes, find the bundle input that changed before anything is recorded again — Expected: PASS.

- [ ] **Step 5: Commit** with the security checks in the body (J6: null-prototype requests; J5: no send holds the writer; J3: each field is checked in JS and again in Rust):

```bash
git add crates/ferrobase-js client
git commit -m "js: the mail primitive of server code"
```

### Task 9: The mail of server code in the binary **[Security]**

**Files:**
- Create: `crates/ferrobase/tests/mail_app.rs`
- Modify: `crates/ferrobase/src/mail_service.rs` (`impl AppMail for MailService`, the rate window), `crates/ferrobase/src/backend.rs` (`pool.attach_mail(mail.clone())` next to `attach_files`), `crates/ferrobase/tests/mail_serve.rs` (V7)

**Interfaces:**
- Consumes: Tasks 1, 2, 4, 5, 7, 8.
- Produces: `impl ferrobase_js::mail::AppMail for MailService` (the rate window uses the `clock` that `MailService::open` of Task 7 takes).

**Rules (rulings 18 to 20):**
- The order of the checks: the rate (a fixed window of 60 000 ms from the first send of the window on the clock; a clock that went back starts a window; over `sends_per_minute`: `rate_limited`, "server code sends at most <n> mails a minute (mail.sendsPerMinute)"); `to` and `replyTo` through `parse_address` (`invalid_request`); a template: `is_fixed` is `invalid_request` ("a template of auth cannot be sent by server code"), not `has` is `not_found`, the render runs in `spawn_blocking` (its `TemplateError` is `invalid_request` with its fixed text); then `build`; then the transport.
- `capture`: `CaptureMailer::send(Mail { kind: MailKind::App, to, subject, text, html, link: None, reply_to })` in `spawn_blocking`; the answer `{ transport: "capture", code: None }`. `smtp`: `SmtpSender::send(Lane::App, message).await`; `Refused` is `mail_refused`, each other `SendError` is `mail_failed`; the message is the `Display` of the error. The answer `{ transport: "smtp", code: Some(code) }`.
- A log line at `warn` for a failure ("a mail of server code was not sent", with `kind = "app"`, `code` (the `SendError::code()`) and `smtp_code`), at `debug` for a send; no address, subject or text.
- The `MailService` is attached to the pool in `finish_backend` (`serve` and `dev`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; each wait in `HANG_GUARD`; the sink holds its port.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/mail_app.rs` (a `MailService` made with `open` in a temporary data directory, templates from a temporary `mail/` with `welcome.txt` = `"Subject: Hi {{ name }}\n\nHello {{ name }}"`, `AuthCredentials` unbound (no username), a `TestClock`; calls of `AppMail::send` directly):
  - **P1 `capture_keeps_the_app_mail`:** transport `capture`: `Template { name: "welcome", data: {"name": "Ann"} }` to `ann@b.example` gives `AppMailSent { transport: "capture", code: None }`; the last line of `captured-mail.jsonl` has `kind` `"app"`, `to` `ann@b.example`, `subject` `Hi Ann`.
  - **P2 `smtp_to_the_sink`:** transport `smtp` (`none`, `127.0.0.1`, the sink port), `from` `Acme <noreply@a.example>`, `mail.replyTo` `help@a.example`: a `Given` mail with `reply_to` `r@b.example` gives `code: Some(250)`; the sunk data holds `From: Acme <noreply@a.example>`, `To: ann@b.example`, `Reply-To: r@b.example`; a second mail with no `reply_to` has `Reply-To: help@a.example`.
  - **P3 `the_rate`:** `sends_per_minute` 2, capture: two sends `Ok`, the third `Err` with the code `rate_limited`; the clock moves 60 000 ms: the next is `Ok`. A send that fails on its address still counts (with 2 sends: one bad address, one good, then the third is `rate_limited`).
  - **P4 `templates_of_auth_and_unknown_names`:** `template: "reset"` is `invalid_request`; `template: "nope"` is `not_found`; a template that loops (`loop.txt` with the nested range of T4) is `invalid_request` and the message holds `out_of_fuel`.
  - **P5 `refusals`:** a sink with `refuse_rcpt: Some(550)`: `mail_refused` with a message that holds `550` and no `@`; `refuse_data: Some(451)`: `mail_failed`.
  - **P6 `one_connection_stays_for_auth`:** pool 2, `hold()`: two app sends in tasks; `sessions_reach(1)`; a mail of auth through `service.mailer()` on a `std::thread` reaches a second session (`sessions_reach(2)`); `open()`; all end with a sent mail (`messages_reach(3)`).
  - **P7 `no_address_or_subject_in_the_logs`:** with `Capturing` around P2 and P5 (subject `subj-marker-p7`): no event holds `ann@b.example`, `r@b.example` or `subj-marker-p7`; one warn of P5 holds `mail_refused` or `refused` and `550`.
  In `crates/ferrobase/tests/mail_serve.rs`, **V7 `a_route_sends_a_mail`:** a fixture app with a route that runs `return { sent: await mail.send({ to: 'ann@b.example', subject: 'Hi', text: 'Hello' }) }` (the form of `tests/common/key_routes.rs`); `serve` with the default transport; a call of the route answers `{"sent": {"transport": "capture", "code": null}}`, and `captured-mail.jsonl` has a line of kind `app`.

- [ ] **Step 2: Add `impl AppMail` that refuses with `mail_failed`**, run `cargo test -p ferrobase --features test-support --test mail_app --test mail_serve` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test mail_app --test mail_serve --test mail_smtp --test serve --test dev_backend` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (P3: the rate; P4: no template of auth; P5, P7: no address in an error or a log; P6: auth keeps a connection; ruling 18: server code sets no header but `Reply-To`):

```bash
git add crates/ferrobase
git commit -m "ferrobase: server code sends mail through the mail service"
```

## Stage E: the end

### Task 10: The documents and the full suites

**Files:**
- Modify: `README.md` (a section "Email": the keys `mail.*` with an example `ferrobase.toml`, `ferrobase config secret set mail.smtp.password`, the security values and the loopback rule of `none`, the capture default and its warning, the templates of `mail/` with the subject line and the values of each kind of auth, `mail.send` of server code with its errors and `mail.sendsPerMinute`, and what `dev` does with a changed template by ruling 22), `crates/ferrobase/tests/readme.rs` (the section exists and names `mail.smtp.password`, `mail/reset.txt`, `mail.send` and `mail.sendsPerMinute`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-3 built; a section 7.1 "Changes made during the build" with each ruling of this plan that changed or settled the text of section 7: rulings 2, 3, 5, 8, 10, 11, 12, 14, 15, 18, 19, 20, 21, 22, and section 14: `lettre` with no `hostname`, `minijinja` with no `serde`), `docs/specs/2026-11-30-ferrobase-design.md` (the "Email" line of section 4 points to spec section 7; the 1e row of section 12 says "1e-1, 1e-2 and 1e-3 built")

**Interfaces:**
- Consumes: each task.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README section and the spec changes. Run again — Expected: PASS.

- [ ] **Step 2: The full suites, one time (the controller, on the Linux machine).** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support`, `pnpm --dir client test`, `pnpm --dir client typecheck`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 3: Commit:**

```bash
git add README.md crates docs
git commit -m "docs: the email of part 1e-3"
```

## After the last task

Report to the owner: what is proved (the tests of each task), the five items of "For the owner", and what is not proved: a send to a real relay on the internet with the Mozilla roots (the tests use the dev CA), the time limits of a relay that does not answer (no test may wait for a real time bound), a relay that asks for `AUTH CRAM-MD5` or OAuth (only `PLAIN` and `LOGIN`), the copy of the password that `lettre` keeps (fact F9), and the delivery of a mail of auth that the server's crash drops (spec ruling 20).

## Self-review record

- Spec coverage (section 7): `SmtpMailer` behind `Mailer` (Task 7, the `Mailer` of `MailService`), `mail.transport` and the capture warning (Tasks 6, 7: V2), the keys with their defaults and `none` only on loopback (Task 6: s9, s10; Task 4: E6), the secret password (Tasks 6, 7: X7, V5), `pool` (Task 4: E9), the queue stays in memory (no change to `mail_queue.rs`), `Mail.html` and templates of each kind with the app's `mail/<kind>.txt` and `.html` and the build check (Tasks 1, 5, 7: A2, V3), `minijinja` with HTML escape, no loader, no include, fuel, fixed values (Tasks 1, 5: T2 to T5, A3), `mail.send` with `to, subject, text, html, template, data, replyTo` and retries by the job (Tasks 8, 9), no address, subject or text in a log (Tasks 4, 7, 9: E12, V4, P7), the sink in `test-support` (Task 3), STARTTLS with the dev CA (Task 4: E1), a 5xx is one warning and `mail.failed` (Task 7: V4), header injection in a name (Task 2: M3), a loop stopped by fuel (Task 1: T4). Spec section 13 item 8 (`minijinja`): Task 1. Section 14: `lettre` =0.11.26 and `minijinja` =3.1.0, with the changes of rulings 2 and 3.
- Names: the table "Names that the tasks share" was checked against each Interfaces block: `Templates::load(Option<&Path>, &[Fixed])`, `build(&Sender, &OutgoingMail, [u8; 16])`, `SmtpSender::start(SmtpConfig, Arc<dyn Credentials>)`, `send(Lane, Message)`, `MailService::open(&MailSettings, &Path, Arc<Templates>, &str, Arc<AuthCredentials>, Arc<dyn Clock>)`, `Pool::attach_mail(Arc<dyn AppMail>)`.
- The Review Focus lines each have a test: M3/M4; E2/E3/E4; E8/V5; T3/T4/T5/T8/T10; E10/P3/P6.
- No placeholder: each step names its test, its command and its expected result; the tests that a task writes in prose list each assertion with its value.
