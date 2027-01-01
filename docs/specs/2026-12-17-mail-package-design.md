# The mail protocols package `mailproto` (SMTP, submission, IMAP, outbound delivery): design

Date: 2026-12-17
Status: The owner decisions of section 5 are approved by the owner (2026-12-17). The rulings of section 30 are decided by this design. The owner answered the items of section 31 on 2026-12-17 (section 5.1).
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 12 (the sub-projects: the mail package is a product Rust package after sub-project 4; shard mode is sub-project 9). Builds on `docs/specs/2026-12-14-packages-4-design.md` (section 12: Rust packages; section 12.6: listeners; section 12.8: the first Rust packages; section 23, item 3: the crate name `ferrobase-pkg-mailproto`; section 26: what 4b to 4f built), on `docs/specs/2026-12-14-js-3c-registries-listeners-design.md` (3c-1 registries, built; 3c-2 and 3c-3 listeners, deferred; the crate `ferrobase-listen` of section 8.1), on `docs/specs/2026-12-12-services-1e-design.md` (1e-2 files, 1e-3 the outbound mailer, 1e-7 push, 1e-8 TLS), on `docs/specs/2026-12-07-data-core-1d-fts-design.md` (FTS), and on the DAV design on branch `dav-design` (`docs/specs/2026-12-17-dav-package-design.md`, called "the dav spec" below: section 8, the core handles of dav-1a and dav-1b; section 18.4, which waits for the iMIP handle of this spec).

The mark **[hard]** shows a decision that is hard to reverse: a stored format, a name that clients or operators keep, a public name.

## 1. Goal

The `mailproto` package (the mail protocols package) is a complete mail server for the users of one Ferrobase app.

- It receives mail for the app's domains on port 25, or from a mail provider by a signed webhook. It checks SPF, DKIM, DMARC and ARC on each message, and it runs a filter chain.
- It stores each message one time, as the raw bytes, with a small index that the web app and the native app read through sync.
- It serves standard mail clients: IMAP on port 993 and SMTP submission on ports 465 and 587.
- It sends mail through one outbound transport for each deployment: direct to MX with its own queue and DKIM signatures, a smarthost relay, or a provider API (Postmark first).
- It manages domains, addresses, shared mailboxes, groups, quotas, DKIM keys and the DNS records that an admin must publish.
- It is at tinycld parity or better (section 4).

The package owns its schema. The app adds the UI and its own rules on top, and it joins the mail flow through registries (section 23). The client UI waits until the tinycld port (owner decision 10); this spec gives the APIs only.

## 2. Not in the mail package (v1)

| Item | Where it goes |
|---|---|
| The web and native mail UI (thread list, composer, settings screens) | The tinycld port (owner decision 10). This spec gives the collections and routes that the UI uses |
| JS listeners (3c-2, 3c-3) | Deferred, as 3c says. The mail protocols are Rust (owner decision 3) |
| POP3, IMAP on port 143 with STARTTLS, JMAP, ManageSieve, Sieve scripts | Later. Rules of the app use the registry `mailproto.delivered` (section 23) |
| LMTP, mail forwarding to outside addresses, ARC sealing | Later. The package never forwards a received message to another host in v1 |
| Outbound TLS-RPT reports (RFC 8460) and DMARC aggregate reports that we send | Later. The package publishes no `rua` address. It honours MTA-STS of other domains (section 16.4) |
| A signed Apple configuration profile | Later. v1 gives an unsigned profile (ruling 33) |
| Zero-downtime hand-off of mail sockets | Not built for any listener (packages-4, section 26, 4b: "The socket hand-off of section 12.6 is not built"). A restart closes mail connections; clients retry (section 32, risk 6) |
| Shard mode, a front that routes mail connections to shards | Sub-project 9. This design keeps no process-wide state (section 7.4) |
| AI classification, automation rules, the image proxy, folder count rows | The app, through the registries and the collections. Not part of the package |

## 3. Terms

| Term | Meaning |
|---|---|
| Raw message | The bytes of one message as RFC 5322 text, with the trace headers that the package adds at receipt (section 10.1) |
| Raw blob | The raw message in the content-addressed files store of 1e-2 |
| Index row | The `mailproto/messages` row of one message in one mailbox. It holds the UI headers, the thread keys, the snippet, the part list and the auth results |
| Part list | The list of MIME parts of a raw message with the type, the name, the size and the byte range of each part inside the raw blob (section 10.2) |
| Mailbox | A store of messages. It is `personal` (one owner) or `shared` (many members) |
| Address | One `local@domain` that routes to one mailbox or to one group |
| Identity | An address that a user may send as, with a display name |
| State row | The state of one message, shared by the members of its mailbox: its folder and its flags (`mailproto/states`). The state row of a draft is shared too |
| Folder | A container of a mailbox, shared by its members: `inbox`, `sent`, `drafts`, `archive`, `junk`, `trash`, or a folder that a writer made |
| Transport | The outbound path of the deployment: `direct`, `relay` or `postmark` (section 16.1) |
| Queue | The durable list of outbound messages that wait for delivery (section 16.2) |
| Verdict | The result of the filter chain for one message: `accept`, `junk`, `reject`, `discard` (section 14) |
| Auth results | The SPF, DKIM, DMARC and ARC results of one inbound message (section 12.4) |
| iTIP handle | The pair of core traits through which `dav` sends invitations by mail and receives them from mail (section 22.1) |
| The listen layer | The core crate `ferrobase-listen`: accept loops, caps, throttle, TLS and STARTTLS for Rust package listeners (section 8.1) |

## 4. tinycld today and the Ferrobase mail package

tinycld serves mail from the feature package `mail/server/*.go` and the core helpers `core/server/{mailer,mailproto,davauth,maildomains}`. The libraries are `go-smtp`, `go-imap/v2`, `bluemonday` and the Postmark REST API.

| Area | tinycld today | Ferrobase `mailproto` |
|---|---|---|
| Storage of a message | Fields and files: `body_html`, `raw_headers`, one PocketBase file for each attachment (`mail/README.md:198-209`). IMAP FETCH builds RFC 5322 again from the fields (`mail/README.md:289`) | The raw bytes, one time, in the content-addressed store. An index row with byte ranges. FETCH serves the stored bytes (section 10) |
| What FETCH keeps | A built message: DKIM signatures, S/MIME and PGP of the original fail | The exact bytes: a client can verify DKIM again, and S/MIME and PGP work |
| DKIM signing of outbound mail | None: "signing is out of scope for v1" (`mail/server/smtp_provider.go:43-46`) | Keys made and rotated by the package; each direct and relay message is signed (section 16.7) |
| Outbound queue and retries | None. A direct send runs once in the request (`core/server/mailer/smtp.go:88`); a failed send returns the error | A durable queue with backoff, a delay warning and DSN bounces (sections 16.2, 16.8) |
| Outbound TLS | Opportunistic: a failed STARTTLS falls back to plain text (`core/server/mailer/smtp.go:197-200`) | STARTTLS, MTA-STS of the other domain, optional DANE (section 16.4) |
| Inbound auth checks | None: no SPF, DKIM, DMARC or ARC on received mail | Each message, with the results stored and given to the filter chain (section 12.4) |
| Spam and virus checks | None | A built-in filter, optional rspamd, ClamAV and a JS filter (section 14) |
| Inbound webhook | The URL itself is the credential: "there's no signature" (`mail/README.md:250`; `mail/server/endpoints_inbound.go:37`) | A credential in a header, checked constant-time, never in the URL; a signature where the provider signs (section 13) |
| Quota | One deployment-wide total from `total_size` (`mail/server/register.go:80-87`) | A quota for each mailbox, with standard SMTP and IMAP refusals (section 10.7) |
| IMAP UIDs | One counter for each mailbox; a folder is a view (`mail/server/imap_uid.go:51`) | One UID space for each folder of each mailbox, so a move gives a new UID as RFC 3501 requires (section 18.4) |
| IMAP extensions | IDLE, UID validity (`mail/README.md:27`) | IDLE, MOVE, UIDPLUS, CONDSTORE, QRESYNC, ENABLE, LITERAL+, SPECIAL-USE, NAMESPACE, QUOTA (section 18.1) |
| State of a message | One row for each thread and user: each user has an own read mark, folder and star (`mail/README.md:210-214`) | One row for each message, shared by the members of the mailbox: folder, read, starred, labels, Sent, snooze and mute are the same for each member. A draft is shared by the members of its mailbox too. IMAP flags are exact for each message (ruling 8). **A parity change:** tinycld keeps the thread state for each user; `mailproto` keeps it for each mailbox (owner decision 2026-12-22, section 34) |
| Sign-in of mail clients | The account password (`core/server/davauth/davauth.go:71`) | App passwords with the scope `mail`, or the account password with no second factor (dav-1a) |
| TLS of mail ports | Cert files or autocert, by env (`core/server/mailproto/tls.go:145`) | The core certificate store and ACME: the mail host name joins `tls.domains` (section 8.3) |
| Client setup | Autoconfig, Autodiscover, Apple profile (`mail/server/client_discovery.go:39`, `client_profile.go:40`) | The same, plus MTA-STS policy publication (sections 20.5, 21) |
| Send limits and containment | `checkSendAllowed` (`mail/server/send_gate.go:53`), sender containment (`mail/server/sender_containment.go:38-56`) | The same gate and containment, ported (section 16.9) |

What tinycld lacks that this package adds: DKIM signing, a durable outbound queue with retries and DSNs, SPF/DKIM/DMARC/ARC checks of inbound mail, a spam and virus filter chain, raw byte-exact storage, per-mailbox quotas, signed or header-authenticated webhooks, MTA-STS (publish and honour), per-folder IMAP UIDs and CONDSTORE/QRESYNC.

How tinycld hosting routes ports (for reference only): a router holds ports 25, 465 and 993 and passes each org's connections to a Unix socket of that org's process (`hosting/tenantmain/tenantmain.go:173-175`); the mail package serves sockets that it is given (`mail/README.md:39`). Ferrobase has no such front until sub-project 9. Section 8.1 keeps the accept source behind a trait so that a later front can give connections to a shard.

## 5. Owner decisions

The owner made these decisions on 2026-12-17. They are approved. This section records them as given; later sections give the details.

1. **The package.** Crate `ferrobase-pkg-mailproto`, package `mailproto` (the owner decision of 2026-12-21; the decision of 2026-12-17 was crate `ferrobase-pkg-mail`, package `mail`, feature `pkg-mail`, section 34), cargo feature `pkg-mailproto` on by default, inactive until configured (the required settings are ruled in section 6.3). The package owns its schema as collections that apps and clients sync: domains, mailboxes (personal and shared), members (users and groups, with roles), addresses (one address to one mailbox or one group), identities (send-as), threads, messages (the index), the message state (folder, read, starred and the other flags; one shared row for each message since the owner decision of 2026-12-22, section 34), and private tables for DKIM keys, the outbound queue and the IMAP UID state. The app adds UI and rules; the package registers hooks.
2. **Storage.** The raw RFC 5322 bytes of each message are stored one time as a blob in the content-addressed files store. A small index holds the UI headers, the flags, the thread keys, a snippet of about 200 characters, and for each MIME part: the type, the name, the size, and the byte offset and length inside the raw blob. Bodies and attachments are read by byte range and decoded on read. Sanitized HTML is made at the first read and cached. IMAP FETCH serves the stored bytes (exact; DKIM verification again, S/MIME and PGP keep working). FTS covers the extracted text, attachments included.
3. **The listen layer.** A core crate `ferrobase-listen`, used by mail: public binds through `listeners.bind` (the loopback-only rule is lifted for packages that declare listeners), TLS by SNI from the certificate store with a mail TLS configuration (no ALPN), STARTTLS (25, 587) and implicit TLS (465, 993), connection caps, a per-address throttle, an idle limit and handshake caps. The protocol state machines are Rust, in the mail package. App code joins through registries and hooks, not for each frame. The JS listeners of 3c stay deferred.
4. **Inbound SMTP.** An own server on `smtp-proto` (0.2 or later; 0.1.x was AGPL). Port 25 as MX with STARTTLS, or a provider webhook (signed and verified, not a bare URL secret). For each message: SPF, DKIM, DMARC and ARC verification (`mail-auth`), stored on the message and usable by rules; a DNSBL lookup; a size cap; then the inbound filter hook (a registry): the built-in filter (auth results, the DMARC policy action, heuristics), optional rspamd, ClamAV or a JS filter. An unknown recipient gets `550 5.1.1`. Group addresses fan out; plus addressing; catch-alls.
5. **Submission and IMAP.** Submission on 465 and 587 and IMAP on 993 (IMAP4rev1 with IDLE, MOVE, UIDPLUS, CONDSTORE, QRESYNC, ENABLE and LITERAL+, as `imap-codec` supports them), on `imap-codec` and `imap-next`. Sign-in through the Basic handle of dav-1a with the scope `mail` (app passwords, or the account password without a second factor; the tinycld guards). Submission checks MAIL FROM against the user's addresses and identities, and runs the send gate.
6. **Outbound.** A provider interface with three transports, all built: direct to MX (own queue and MX selection, `lettre` for each delivery, DKIM signatures with `mail-auth`, retries with backoff, DSN bounces), a smarthost relay (it extends `ferrobase-mail`), and a provider API (Postmark first, with signed delivery, bounce and complaint webhooks). One transport for each deployment. A shared durable queue, send limits (hourly, daily) and sender containment (tinycld `send_gate`, `sender_containment`).
7. **Domains.** tinycld parity (custom domains with MX, SPF, DKIM and DMARC checks and an hourly check again, coverage rules, identities), plus per-mailbox quotas, DKIM keys made and rotated by the package with the DNS records shown to the admin, catch-alls, plus addressing, and autoconfig, Autodiscover and Apple profiles for client setup.
8. **Integration.** An iMIP handle that `dav` uses as an optional peer (outgoing invitations, and the hand-off of incoming REQUEST and REPLY; both directions are defined here; dav spec section 18.4 waits for this). Push for new mail through the core notify path. Live web updates through sync.
9. **Crates.** `smtp-proto` 0.2 or later, `imap-codec` and `imap-next`, `mail-parser` (approved although it has unsafe SIMD code: it is a third-party crate), `mail-auth`, `lettre`, `hickory-resolver`. `viaspf` (GPL) is refused. No Stalwart server crate. A missing piece is vendored.
10. **Controller rulings (accepted).** The mail host names join `tls.domains` automatically and get ACME certificates. The package publishes an MTA-STS policy and honours the MTA-STS policy of other domains on outbound mail. Outbound DANE is optional (a setting). The client UI waits until the tinycld port (APIs only now). No process-wide state (shards come later).

### 5.1 Owner answers of 2026-12-17

The owner answered the items of section 31 on 2026-12-17. These answers are binding. Later sections follow them.

1. **Postmark inbound.** The ruling is accepted: HTTP Basic credentials in a header, set through the Postmark API, checked constant-time, with an optional source address allow list (section 13.2). It is a **known limit** against the rule "signed and verified" of decision 4, because Postmark signs no webhook. A provider that signs is checked by its signature.
2. **Virtual folders.** IMAP has the virtual folders "All Mail" and "Starred" (tinycld parity). Each has its own UID space, mapped to the same state rows (section 18.3.1). This reverses the first ruling of this spec.
3. **Attachment text.** The registry `mailproto.extract` stays. The built-in extractor is **omnidoc** (the owner's MIT Rust document toolkit, `github.com/nathanstitt/omnidoc`) for PDF, OOXML and the other formats that it reads. It runs in a separate worker process with limits on time, memory and output (section 10.6.1), so PDF and office attachments are searchable with no app code.
4. **Groups are a core feature.** A new small core part, `core-groups`, adds the core collections `groups` and `group_members` with rules, for each package. The mail package uses them and does not own groups (sections 9.1, 9.2, 29).
5. **Formats accepted.** The listener names, the index field `delivered_to`, the state rows for each message and user (replaced by one shared row for each message, owner decision 2026-12-22, section 34), the UID scheme, the DKIM selector names, and the settings, registry and schema formats are accepted as written.

### 5.2 Owner answers of 2026-12-23 (mail-3)

The owner answered the questions of mail-3 on 2026-12-23. These answers are binding. Section 34 (mail-3) gives the details.

1. **Q1: a core change.** Core gets `PackageFiles::temp()`. DATA and BDAT spool to it.
2. **Q2: no vendored `mail-auth`.** The package uses the published `mail-auth` 0.17.3. The package's DNS fills its caches before the checks.
3. **Q3: no `aws-lc-rs`.** `mail-auth` uses the feature `rust-crypto`.
4. **Q4: a header section that is too large.** Port 25 refuses it with `552 5.3.4`. The webhook path stores it as `junk` with the reason `header_too_large`. This changes ruling 5 of section 30.

## 6. The package

### 6.1 The declaration

| Field | Value |
|---|---|
| `name` | `mailproto` **[hard]** (owner decision 2026-12-21: the name `mail` stays free for an app package, section 34) |
| `crate_name` | `ferrobase-pkg-mailproto` (`crates/ferrobase-pkg-mailproto`) |
| Cargo feature | `pkg-mailproto` of the binary, added to `default` (packages-4, section 26, 4b: "a product build adds `pkg-mailproto` and `pkg-dav` to `default` when those packages exist"). One line in `crates/ferrobase/src/rust_packages.rs:18-35` |
| `version` | The crate version |
| `peer_versions` | None. `dav` names `mailproto` as an optional peer, not the reverse (section 22.1) |
| `schema` | `schema.ts` in the crate, compiled JSON checked in (packages-4, section 12.3). Section 9 |
| `migrations` | `0001_mail.sql` (collections, private tables, the FTS objects of 1d) |
| `private_tables` | `_mailproto_dkim_keys`, `_mailproto_queue`, `_mailproto_queue_rcpts`, `_mailproto_imap_folders`, `_mailproto_imap_uids`, `_mailproto_imap_vanished`, `_mailproto_send_log`, `_mailproto_mta_sts`, `_mailproto_webhook_events`, `_mailproto_cursors`, `_mailproto_after_commit` (section 9.3) |
| `registries` | `mailproto.filters`, `mailproto.delivered`, `mailproto.beforeSend`, `mailproto.extract` (section 23) |
| `config` | Section 27 |
| `secrets` | `relay.password`, `postmark.serverToken`, `postmark.webhookSecret`, `rspamd.password` (section 27) |
| `required` | `hostname`, `outbound` (section 6.3) |
| `listeners` | `smtp` (25, STARTTLS), `submission` (587, STARTTLS), `submissions` (465, implicit TLS), `imaps` (993, implicit TLS) **[hard]** |
| `top_level_paths` | `/.well-known/mta-sts.txt`, `/.well-known/autoconfig`, `/mail/config-v1.1.xml`, `/autodiscover/autodiscover.xml`, `/Autodiscover/Autodiscover.xml` **[hard]** |
| `exact_paths` | `/.well-known/mta-sts.txt`, `/mail/config-v1.1.xml`, `/autodiscover/autodiscover.xml`, `/Autodiscover/Autodiscover.xml`: each takes only itself, so a path below it goes to the app (plan mail-2, ruling 62) |
| `capabilities` | `fetch: ["*"]` (MX hosts, MTA-STS policy hosts, the provider, rspamd); `listen` the four names |
| `has_seed` | `true`: a seed with two domains, three users, a shared mailbox, a group and a small set of messages (section 28.6) |

- The core `mail.*` keys of 1e-3 (the mailer of auth and of `mail.send`) are a different namespace. The package keys are `pkg.mailproto.*` (packages-4, section 26, 4b). The two never share a key.
- The routes of the package are below `/api/mailproto/` (packages-4, section 12.6). `mailproto` is not a core segment of `/api/` (`crates/ferrobase/src/http.rs:24`: `auth`, `files`, `push`).
- `/mail/config-v1.1.xml` is one exact path. It does not take the whole `/mail/` prefix: a declared path hides only the paths that belong to it (`crates/ferrobase/src/rust_runtime.rs:57-64`). So the client mount of a JS package named `webmail` or of the app is not touched.

### 6.2 Installed and active

- A Rust package is installed only when the app names it, or when a required peer needs it (packages-4, section 26, 4b). An app that wants mail names `mailproto` in its base set.
- An installed `mailproto` with no value for a required key is **inactive** (packages-4, section 12.4). Its collections exist and sync; its routes answer 503 `package_inactive`; it binds no listener and starts no task.
- An active `mailproto` starts its tasks (section 7.4) and serves each listener that the operator binds (section 8.2). A listener with no bind serves nothing. So an active package with no bind is a valid state: for example, the provider transport with the webhook inbound and no IMAP.

### 6.3 The required settings

| Key | Why it is required |
|---|---|
| `pkg.mailproto.hostname` | The DNS name of the mail server: the MX target, the EHLO name, the IMAP and SMTP host of clients, the `authserv-id` of Authentication-Results, and a TLS name (section 8.3). No safe default exists: a wrong name breaks delivery and TLS |
| `pkg.mailproto.outbound` | `direct`, `relay` or `postmark`. The choice decides how the deployment's mail reaches the world and which DNS records the admin publishes. A default would send mail in a way that the operator did not choose |

Each other key has a safe default (section 27). The inbound mode (`pkg.mailproto.inbound`) defaults to `smtp`; the listener of port 25 still serves only when the operator binds it.

## 7. Architecture

### 7.1 Layers

```
Sockets: listeners.bind → ferrobase-listen (core)          HTTP (axum, the core's port)
 ├─ caps, throttle class L, handshake caps, idle limits     └─ /api/mailproto/…, top-level paths
 ├─ TLS by SNI (mail TLS config) or STARTTLS                    ├─ webhooks (provider)
 └─ Handler of each listener (crate ferrobase-pkg-mailproto)         ├─ send, drafts, parts, html, domains
     ├─ smtp (25): smtp-proto session                           └─ autoconfig, autodiscover, MTA-STS
     ├─ submission (587, 465): smtp-proto session + AUTH
     └─ imaps (993): imap-codec + imap-next session

Pipelines (crate ferrobase-pkg-mailproto)
 ├─ inbound: parse (mail-parser) → auth (mail-auth over the Dns trait) → DNSBL → filters
 │            → route (addresses, plus, catch-all, groups) → quota → store → deliver
 ├─ outbound: build or accept raw → send gate → DKIM sign (mail-auth) → queue
 │            → transport: direct (MX, lettre, MTA-STS, DANE) | relay (ferrobase-mail) | postmark
 ├─ IMAP view: folders, UID maps, CONDSTORE/QRESYNC, IDLE
 └─ domains: DNS checks, DKIM keys, coverage, MTA-STS policy

Core handles used: Basic verify (dav-1a), as_user and system (dav-1b), files (dav-1b),
change sequence and departures (dav-1b), seal and mac, push, user admin, change follower,
typed peer handles, TLS names (section 8)
```

### 7.2 One inbound message (port 25)

1. The listen layer accepts the TCP connection. It checks the caps and the throttle class L (section 8.1). A refusal closes the socket with no byte.
2. The SMTP session sends `220`. EHLO offers STARTTLS. The client upgrades (STARTTLS is offered on port 25, not required: RFC 3207, section 4).
3. MAIL FROM and RCPT TO: each recipient is resolved (section 11). An unknown recipient gets `550 5.1.1`. A known recipient whose mailbox is full gets `452 4.2.2`. The DNSBL result of the client address is known before the first RCPT (section 12.3).
4. DATA: the bytes stream to a temp file with the size cap. The end of DATA runs SPF, DKIM, DMARC and ARC (section 12.4), then the filter chain (section 14).
5. A `reject` verdict answers `550 5.7.1` and stores nothing. Else the package writes the raw blob one time, then an index row, a thread and one state row for each target mailbox, in one transaction for each mailbox (section 15). Then it answers `250 2.0.0`.
6. After the commit: the `mailproto.delivered` registry, the iTIP hand-off (section 22.1), the push batch (section 22.2), and the IDLE wake-up of IMAP sessions (section 18.8). Sync sends the new rows to the web app.

### 7.3 Threads

- `PackageDb` and the handles of dav-1b block the thread (`crates/ferrobase-data/src/package_scope.rs:13-14`). The package runs each database call in `spawn_blocking`, as `dav` does.
- Parsing a message (`mail-parser`), text extraction, HTML sanitizing and DKIM signing of a large message run in `spawn_blocking`.
- Network work (SMTP, IMAP, DNS, outbound delivery, webhooks) is async.

### 7.4 State

- The package keeps no `static` value, no global cache and no process-wide lock (master spec, section 12, rule of 2026-12-15; owner decision 10).
- These are fields of the package instance, which is a value of the app object (`RustPackages`): the queue worker, the domain check task, the push batch buffers, the IMAP session table for IDLE, the DKIM key cache, the DNS resolver, the listen handles. In shard mode each org has its own app object and so its own values.
- Durable state is in the database: the collections (section 9.1) and the private tables (section 9.3). A restart loses only the push batch buffers (at most one batch period of pushes; ruling 37) and open connections.

## 8. New core features

These are core features. `mailproto` uses them first. Each has tests in the core with the test package `fbtest`, not with `mailproto`: the core names no package. They are built in plan parts mail-1a and mail-1b (section 29).

### 8.1 The listen layer: `ferrobase-listen`

3c (section 8.1) named this crate for JS listeners. Owner decision 3 builds it now for Rust package listeners, with no QuickJS. The JS half of 3c stays deferred.

```rust
pub enum TlsMode { Implicit, StartTls, Plain }

pub struct ListenLimits {
    pub max_open: usize,            // open connections of the listener
    pub max_per_peer: usize,        // open connections of one address (/32, or /64 for IPv6)
    pub pending_handshakes: usize,  // connections in a TLS handshake at one time (256)
    pub handshake: Duration,        // the limit of one handshake (10 s)
}

pub trait Handler: Send + Sync + 'static {
    fn serve(&self, conn: Conn) -> BoxFuture<'static, ()>;
}

pub struct Conn { /* AsyncRead + AsyncWrite */ }
impl Conn {
    pub fn peer(&self) -> SocketAddr;
    pub fn local(&self) -> SocketAddr;
    pub fn tls(&self) -> Option<&TlsInfo>;            // server name, version, cipher suite
    pub async fn start_tls(self) -> Result<Conn, ListenError>;   // StartTls mode only, one time
    pub fn read_idle(&mut self, limit: Duration);     // the idle limit of the next read
}

pub struct Listener { /* the accept loops of one socket */ }
impl Listener {
    pub fn serve(socket: std::net::TcpListener, mode: TlsMode, tls: Option<MailTls>,
                 limits: ListenLimits, throttle: Arc<dyn ConnThrottle>, handler: Arc<dyn Handler>,
                 stop: watch::Receiver<bool>) -> Listener;
    pub fn counts(&self) -> ListenerCounts;           // open, accepted, refused by reason, closed by reason
    pub async fn stop(self, grace: Duration);
}
```

- **Caps.** The connection cap of 1e-8 (`ConnCap`, `crates/ferrobase-tls/src/conn_cap.rs:83-106`) counts the open connections of the listener and of one peer. A connection over a cap closes with no byte, and the counts say why.
- **Throttle.** A new class L of the 1c throttle: each accepted connection, by peer address, 600 in 5 minutes (3c, section 8.11). A connection above it closes with no byte.
- **Handshakes.** At most `pending_handshakes` connections are in a TLS handshake at one time. A place is taken before the accept (the model of 1e-8, ruling 9; `crates/ferrobase-tls/src/listener.rs:27-55`). A handshake longer than `handshake` closes the connection. A failed handshake is one `debug` line with no other text.
- **STARTTLS.** A `StartTls` listener gives the handler a plain `Conn`. The handler calls `start_tls` after its protocol says so. The listen layer refuses a second call, and it drops each byte that the client sent after the STARTTLS command and before the handshake (the "STARTTLS command injection" fault, CVE-2011-0411). The handler must have read exactly the command line; the layer checks that its read buffer is empty.
- **Idle.** Each read has the idle limit that the handler set. A read past it ends the connection with a protocol close text that the handler gave (`421 4.4.2` for SMTP, `* BYE` for IMAP).
- **Stop.** At the stop of the package or of `serve`, the layer stops accepting, tells each handler (a `watch`), waits `grace` (default 5 s), then closes each connection.
- **Accept source.** The accept loop reads connections from a trait `Accept` (a `TcpListener` today). A later shard front gives connections through the same trait.
- **Logs.** No log line holds a byte of a connection. The peer address is in `debug` lines only.

### 8.2 `listeners.bind` with TLS

Today a bind has one form, `<package>.<name>=<loopback address>:<port>/plain`, and each other form is `listener_needs_tls` (`crates/ferrobase/src/listener_settings.rs:51-67`). The change:

| Form | Meaning |
|---|---|
| `<package>.<name>` | Bind each address of `tls.bind` on the port of the declaration, with the TLS mode of the declaration |
| `<package>.<name>=<address>:<port>` | Bind one address (any address), with the TLS mode of the declaration |
| `<package>.<name>=<loopback address>:<port>/plain` | As today: plain, loopback only. A `StartTls` listener in this form offers no STARTTLS |

- `ListenerDecl` (`crates/ferrobase-packages/src/rust.rs:38-43`) gains `tls: ListenerTls` with `Implicit` or `StartTls`. A Rust listener with no TLS mode can use the `/plain` form only.
- A TLS form needs `tls.mode` `acme` or `files`. Else the start stops with `listener_needs_tls`, with the key and the value.
- A TLS form of a JS listener stays `listener_needs_tls` (3c-3 is deferred).
- A port below 1024 needs `CAP_NET_BIND_SERVICE`. A refusal of the OS is `listener_bind` with the OS error (3c, section 8.2). The README says so.
- The checks of `check_binds` (`listener_settings.rs:127-158`) stay: `listener_unknown`, `listener_port_conflict` (also against `tls.port` and `tls.httpPort` on overlapping addresses), a name bound two times. An IPv6 address is bound with `IPV6_V6ONLY`.
- `dev` and `test-server` bind each listener of an active package on `127.0.0.1` with a free port, plain, as 4b does. The ready line has the `listeners` map.

### 8.3 The mail TLS configuration and TLS names

- **The configuration.** `ferrobase_tls::listener::mail_server_config(resolver, default_name)`: `ring`, TLS 1.2 and 1.3, no client certificate, **no ALPN** (a client's ALPN offer is ignored), and a resolver that gives the certificate of the server name of the client. The HTTPS configuration has ALPN `[http/1.1, acme-tls/1]` (`crates/ferrobase-tls/src/listener.rs:61-68`); the mail configuration never serves `acme-tls/1`, so a TLS-ALPN-01 challenge is never answered on a mail port.
- **No server name.** Many SMTP clients send no SNI. The core resolver gives the first name of `tls.domains` then (`crates/ferrobase-tls/src/resolver.rs:109-119`). The mail resolver gives the certificate of `pkg.mailproto.hostname` then.
- **An unknown server name** aborts the handshake, as on the HTTPS listener (1e-8, ruling 12).
- **Renewal.** The resolver reads the watch of each name (`Tls::certificate`, `crates/ferrobase-tls/src/service.rs:176`), so a renewal reaches the next handshake. An open connection keeps its session.
- **Static names.** A Rust package can give TLS names at start: `RustPackage::tls_names(&Settings) -> Vec<String>`. The binary adds them to `tls.domains` before `Tls::start` (`crates/ferrobase/src/tls_service.rs:217`), after the names of the operator, with no duplicate. `mailproto` gives `pkg.mailproto.hostname`. In `files` mode the operator's certificate must cover the name; else the start stops with the 1e-8 error `NotNamed`.
- **Dynamic names.** A domain that an admin adds at run time needs `mta-sts.<domain>` and `autoconfig.<domain>` (sections 20.5, 21). `Tls::request_name(name) -> Result<watch::Receiver<…>, TlsError>` adds a name to the resolver and orders its certificate in `acme` mode. The names are kept in a new core table `_tls_names (name, package, added_at)`, so a restart orders them again. `Tls::release_name(name)` removes one. The resolver today has a fixed list of slots (`resolver.rs:19-38`); it becomes a map behind a lock that no handshake holds across an `await`. In `files` mode a request is refused with `TlsError::NamesFixed`, and `mailproto` writes the `warn` line `mail_tls_name_missing` with the name (ruling 13).
- A name is checked before an order: a DNS name of 1 to 253 bytes, not an IP address, and (for `mailproto`) a name below a domain of `mailproto/domains` whose DNS check found the record that points it at the server. So a user cannot make the server order certificates for names that it does not serve.

### 8.4 Package handles

dav-1a and dav-1b add `auth()`, `as_user()`, `system()`, `files()` and `changes()` to `PackageContext`. `mailproto` uses each of them. mail-1b adds these:

| Handle | API | Why `mailproto` needs it |
|---|---|---|
| `seal()` | `seal(label, aad, bytes) -> Vec<u8>`, `open(label, aad, sealed) -> Zeroizing<Vec<u8>>` | DKIM private keys at rest. XChaCha20-Poly1305 with the sub-key of the HKDF label `ferrobase/1/wrap/pkg/<package>/<label>`, as `_secrets` (1e-1, section 5.5). A private table that holds sealed values is listed in `PackageDecl::wrapped_tables`, so a rotation of the master key seals each value again |
| `mac()` | `sign(label, bytes) -> [u8; 32]`, `verify(label, bytes, mac) -> bool` (constant time) | The profile token of section 21.3 and the webhook credential of section 13. Sub-key `ferrobase/1/mac/pkg/<package>/<label>` |
| `push()` | `send(PushRequest) -> PushCount` | New-mail pushes (section 22.2) and the containment notice to admins (section 16.9). The `Pusher` of 1e-7, with `push.sendsPerMinute` |
| `users()` | `disable(user, reason) -> Result<bool, …>`, `admins() -> Vec<UserId>` | Sender containment disables an account (section 16.9). A disable through this handle writes an auth event with the actor `package:mailproto` |
| `follow()` | `follow(after_seq) -> Stream<ChangeBatch>` of the package's own collections and of the core `user_groups` and `group_members` | IDLE, thread summaries and UID maps react to writes of the web app (sections 15.4, 18.8). It reads the change capture of 1a, as packages-4 section 12.2 says ("a change stream of the package's own collections") |
| `handles()` | `PackagePool::handle::<T>(package) -> Option<Arc<T>>` for a typed handle that a Rust package gives | The iTIP handle between `mailproto` and `dav` (section 22.1) |
| `clock()` | The database clock | Queue times, DKIM rotation, tokens; the test clock in tests |

- Each handle is `None` in a context that the binary made without it, as `auth()` of dav-1a (its ruling 19).
- `users().disable` is a narrow write. It cannot enable, delete or change a role. The core refuses a disable of the last owner of the org.
- **Typed peer handles.** `RustPackage::handles(&self, cx) -> PackageHandles` gives typed values (`Arc<dyn ItipTransport>`, `Arc<dyn ItipReceiver>`). The traits live in the core crate `ferrobase-packages` under the module `itip` (generic RFC 6047 terms; no package name). `PackagePool::handle::<T>(package)` gives the handle of an installed, active package, else `None`. A JS package cannot give or take one.

### 8.5 What `mailproto` reuses from dav-1

| dav-1 part | What `mailproto` uses |
|---|---|
| dav-1a | `Auth::verify_basic(name, password, BasicProtocol::Mail, peer)`, the credential cache, the core collection `app_passwords` with the scope `mail` (dav spec section 29). A Basic user acts with the session kind `server` (dav-1a plan, ruling 15) |
| dav-1b | `as_user(user)` for each IMAP and submission write of a user; `system()` for delivery and the writes that the package's own access logic decides (section 15.1); `files()` for the raw blobs and the HTML cache; `changes().watch` and departures for the IMAP UID maps (section 18.4) |
| dav-1c | `call_registry_of` is not used: each `mail.*` registry call goes to each entry (section 23) |

### 8.6 Core groups (part `core-groups`)

The Ferrobase core has no groups today. Owner answer 4 (section 5.1) makes them a core feature for each package. This is a small core part of its own.

| Collection | Fields | Indexes | Read rule | Write rule |
|---|---|---|---|---|
| `user_groups` **[hard]** | `name` (text, 1 to 100 characters), `description` (text) | `name` unique | Each signed-in user who is not a guest | An admin (a role of `auth.managerRoles`) |
| `group_members` **[hard]** | `group_id` (relation `user_groups`, `onDelete: cascade`), `user` (relation `users`, `onDelete: cascade`) | (`group_id`, `user`) unique; `user` | Each signed-in user who is not a guest | An admin |

- The names `user_groups` and `group_id` differ from the words "groups" and "group" in the rest of this spec: `GROUP` and `GROUPS` are SQLite keywords, and the one name gate for SQL text refuses them. Read "`groups`" as `user_groups` and a field `group` as `group_id` in this spec.
- The collections are core collections, as `users` and `app_passwords`. They come with the core migration `0005_groups.sql`, made by the generator. The migration of dav-1a (`0006_app_passwords.sql`) comes after it.
- A package can name them in its relations and rules. A rule tests membership with a subquery on `group_members`.
- `PackageContext::follow()` (section 8.4) also gives the changes of `user_groups` and `group_members`, so a package reacts to a membership change at once.
- A user who is deleted leaves each group (`onDelete: cascade`).
- Tests are core tests with `fbtest`: the rules (a member cannot write, an admin can), the cascade, a rule of `fbtest` that reads `group_members`.

## 9. Schema

### 9.1 Collections **[hard]**

Each collection is `mailproto/<name>` in JS and `mailproto_<name>` in SQL. Columns `id`, `_version`, `_seq` are added by the core. "Server" in a rule column means: no client write; only the package writes.

| Collection | Fields | Unique and other indexes | Read rule | Client writes |
|---|---|---|---|---|
| `domains` | `name` (text, lower case, punycode), `status` (`pending`, `active`, `failing`), `checks` (json: section 20.2), `checked_at` (date), `coverage` (`everyone`, `groups`, `manual`), `inbound` (bool, default true), `outbound` (bool, default true) | `name` | Each signed-in user | Admin: create, delete, `coverage`. Server: the rest |
| `domain_groups` | `domain`, `group_id` (a relation to the core collection `user_groups`) | (`domain`, `group_id`) | Each signed-in user | Admin |
| `mailboxes` | `kind` (`personal`, `shared`), `name`, `display_name`, `owner` (users; personal only; `onDelete: cascade`), `quota_bytes` (int, null: the default), `used_bytes` (int), `message_count` (int) | `owner` | A member (section 9.2) | Admin: create and delete of a shared mailbox, `name`, `display_name`, `quota_bytes`. Server: the rest |
| `members` | `mailbox`, `user` (nullable), `group_id` (nullable), `role` (`owner`, `member`, `reader`) | (`mailbox`, `user`, `group_id`); exactly one of `user`, `group_id` | A member of the mailbox | Admin, or an `owner` of the mailbox who is not a guest |
| `addresses` | `local_part` (text, lower case; `*` is the catch-all), `domain`, `mailbox` (nullable), `group_id` (nullable), `source` (`manual`, `rule`), `closed` (bool, default false; a closed row takes no mail, sends none and keeps its name; "remove address" sets it; a delete is refused while a message names the row, and a domain delete while a message names one of its addresses) (lane mail-gaps, G226) | (`local_part`, `domain`); exactly one of `mailbox`, `group_id` | Each signed-in user | Admin; an `owner` of a shared mailbox who is not a guest, for its own addresses. Server: `source = 'rule'` rows |
| `profiles` | `user` (`onDelete: cascade`), `email_name`, `inbox` (mailbox), `default_identity`, `notify` (`all`, `off`) | `user`; `email_name` | The user; an admin | The user: `default_identity`, `notify`. Admin: `email_name`. Server: the rest |
| `identities` | `user`, `mailbox`, `address`, `display_name` | (`user`, `address`) | The user | The user (the rule checks that the address belongs to the mailbox, and that the user is a writer of it) |
| `folders` | `mailbox`, `name`, `special` (`inbox`, `sent`, `drafts`, `archive`, `junk`, `trash`, or null) | (`mailbox`, `name`); (`mailbox`, `special`) | A member | A writer: create, rename and delete of a folder with no `special`. A delete only of a folder that holds no state row; a folder that holds state rows keeps its mailbox. Server: the six special folders |
| `threads` | `mailbox`, `subject` (normalized), `snippet`, `latest_at`, `message_count`, `has_attachments`, `participants` (text), `latest_subject`, `senders` (json) (lane mail-gaps, G221) | (`mailbox`, `latest_at`) | A member | Server |
| `messages` | Section 9.4 | Section 9.4 | A member of `mailbox`, also for a draft (`direction = 'draft'`) | Server (drafts and sends go through routes, section 16.10) |
| `states` | `message`, `mailbox`, `thread` (null exactly for a draft: the draft marker of the row), `folder`, `seen`, `flagged`, `answered`, `draft`, `deleted` (each bool), `keywords` (text: names with one space between, at most 32), `received_at` (date, copied) | `message` (unique: one row for each message); (`folder`, `received_at`); (`mailbox`, `received_at`); `thread` | A member | A writer: the flags and `keywords` of each row; `folder` of a row that is not a draft (a folder of the same mailbox, not `drafts`). A draft stays in `drafts` until it is sent. Server: create, delete, and the fields `message`, `mailbox`, `thread`, `received_at` |
| `thread_states` | `thread`, `mailbox`, `latest_at`, `unread`, `total`, `flagged`, `folders` (text: the special names of the folders that hold the messages of the thread) | `thread` (unique: one summary for each thread); (`mailbox`, `latest_at`) | A member | Server (derived, section 15.4) |
| `deliveries` | `message`, `recipient` (text), `status` (`queued`, `sent`, `delivered`, `deferred`, `bounced`, `complaint`, `refused`), `code` (text, the enhanced status code), `detail` (text, at most 500 characters), `attempts`, `next_at`, `updated_at` | (`message`, `recipient`) | A member of the message's mailbox | Server |

- A collection rule is in `schema.ts` of the crate. The app cannot change a rule of a collection that it does not own. It adds its own collections and its own hooks on these collections (packages-4, section 10.3).
- `group_id` fields (`members.group_id`, `addresses.group_id`, `domain_groups.group_id`) are relations to the core collection `user_groups` of the part `core-groups` (section 8.6), with `onDelete: cascade`.
- The `admin` test in rules is the core role test (`_user.role` is `owner` or `admin`).
- **Shared state (ruling 8, owner decision 2026-12-22).** Each message has one state row. Its folder, `seen`, `flagged`, `answered`, `deleted` and `keywords` (labels) are the same for each member: a change by one writer is a change for all. Sent, snooze and mute are shared too. A group address does not change: it stores one copy in the personal mailbox of each member of the group (section 11.2).
- **Drafts are shared (owner decision 2026-12-22).** Each member of a mailbox reads each draft of the mailbox, and each writer changes, replaces and sends it. Its `messages` row has `direction = 'draft'` and `sent_by` = the user who wrote it; its state row has the folder `drafts` of the mailbox and no thread. A server invariant holds: `states.thread` is null exactly when `direction = 'draft'`. A draft is decided from `direction` or a null `states.thread`, never from the `draft` flag. When the author is deleted (core 1c spec, section 6a), the user row stays in the state "deleted", `sent_by` keeps its id, and the draft stays. When a seed purges the user row, `sent_by` becomes null and the draft stays. At the send, the draft row is deleted and a new `out` row is stored (section 16.10).
- **The roles.** A **member** of a mailbox is a user who is not a guest and has a `members` row of it, direct or through a group (section 9.2). A **writer** is a member with the role `owner` or `member`. A `reader` member reads the mailbox and writes nothing: no state, no folder, no send (ruling 9). A **guest** reads nothing of a mailbox, also with a `members` row, and writes nothing of it, also with an `owner` row: no `members` row and no address (section 11.3).
- **The cost of the rules.** A rule has at most 8 `exists`; a join step counts 2 (section 34, mail-2, ruling 8). `member` costs 3 and `writer` costs 6. `messages.read`, `states.read`, `folders.read` and `thread_states.read` cost 3; `folders.create` 6; `folders.delete` 7. Two rules are at 8 of 8: `states.update` (a writer; the folder is of the same mailbox; a row that is not a draft does not move into `drafts`) and `folders.update` (a writer; the state check). This is accepted. The planned way out is a derived bool `members.writes`, which makes `writer` cost 3.

### 9.2 The membership rule

A user is a member of a mailbox when a `members` row has the user, or has a group with a row of the core collection `group_members` for the user (section 8.6). The read rule of each mailbox-scoped collection is a subquery of this form on `mailproto/members` and the core `group_members`. The package keeps no copy of group membership in `members` (tinycld has derived rows, `mail/README.md:179-183`); one rule reads both (ruling 10).

### 9.3 Private tables **[hard]**

| Table | Columns | Keys | Purpose |
|---|---|---|---|
| `_mailproto_dkim_keys` | `id`, `domain`, `selector`, `algorithm` (`rsa-sha256`), `private_key` (sealed), `public_key` (DER, base64), `state` (`published`, `active`, `retiring`, `retired`), `created_at`, `active_at`, `retire_at` | PK `id`; unique (`domain`, `selector`) | Section 20.3 |
| `_mailproto_queue` | `id`, `message` (message id, nullable for a DSN), `blob` (file id of the bytes to send), `sender` (MAIL FROM), `user`, `created_at`, `expires_at`, `require_tls` (bool) | PK `id` | Section 16.2 |
| `_mailproto_queue_rcpts` | `queue`, `recipient`, `domain`, `status`, `attempts`, `next_at`, `last_code`, `last_at`, `warned` (bool) | PK (`queue`, `recipient`); index (`status`, `next_at`); index `domain` | Section 16.2 |
| `_mailproto_imap_folders` | `map` (the map key), `mailbox`, `uid_validity`, `uid_next`, `synced_seq`, `database_id` | PK `map` | One UID map. The map keys: the folder id of each real folder, Drafts too; `all:<mailbox>` and `starred:<mailbox>` (these hold no drafts) (section 18.4) |
| `_mailproto_imap_uids` | `map`, `uid`, `state` (state row id), `message`, `modseq` | PK (`map`, `uid`); unique (`map`, `state`) | Section 18.4 |
| `_mailproto_imap_vanished` | `map`, `uid`, `modseq`, `at` | PK (`map`, `uid`) | QRESYNC (section 18.5) |
| `_mailproto_send_log` | `user`, `at`, `recipients` | index (`user`, `at`); index `at` | The send gate (section 16.9) |
| `_mailproto_mta_sts` | `domain`, `policy_id`, `mode`, `mx` (json), `max_age`, `fetched_at` | PK `domain` | The outbound policy cache (section 16.4) |
| `_mailproto_webhook_events` | `provider`, `event_id`, `at` | PK (`provider`, `event_id`) | Idempotent webhook events (section 13) |
| `_mailproto_cursors` | `name` (text, not null), `seq` (int, not null) | PK `name` | The durable commit number of each follow task: `threads`, `reconcile`, and the row `database` (the database id). A task writes its rows first and its cursor after (section 15.4; plan mail-2, ruling 5) |
| `_mailproto_after_commit` | `id`, `kind`, `message`, `mailbox`, `user` (text, `''` for none), `created_at`, `attempts` (default 0), `next_at` | PK `id`; unique (`kind`, `message`, `user`); index `next_at` | Durable work after the commit of a copy. A caller of the store adds its rows to the commit of the copy, so a crash does not lose an iTIP message or a hook call. mail-3 runs them (plan mail-2, ruling 40) |

- `_mailproto_dkim_keys` is in `wrapped_tables` (section 8.4).
- Each private table is trimmed by a package task: `_mailproto_send_log` after 2 days, `_mailproto_imap_vanished` after `qresyncRetention`, `_mailproto_webhook_events` after 7 days, `_mailproto_mta_sts` at `max_age`.

### 9.4 `messages` **[hard]**

| Field | Type | Meaning |
|---|---|---|
| `mailbox`, `thread` | relation | The copy's mailbox and thread. `thread` is null for a draft: a draft gets no thread until it is sent |
| `raw` | file | The raw blob (section 10.1) |
| `size` | int | Bytes of the raw message (RFC 822 size) |
| `direction` | `in`, `out`, `draft` | Received, sent, or a draft |
| `message_id`, `in_reply_to` | text | Without angle brackets; at most 998 characters |
| `references` | text | The last 20 ids of `References`, with one space between |
| `subject` | text | Decoded, at most 1,000 characters |
| `from_name`, `from_address`, `reply_to` | text | The first `From` mailbox, decoded |
| `to_text`, `cc_text` | text | Decoded display forms, at most 4,000 characters each |
| `date` | date | The `Date` header; the receipt time when it is missing or bad |
| `received_at` | date | The time of the commit |
| `snippet` | text | The first 200 characters of the body text, white space folded |
| `has_attachments` | bool | A part with disposition `attachment`, or a named part that is not text |
| `parts` | json | The part list (section 10.2) |
| `auth` | json | The auth results (section 12.4); empty for `out` and `draft` |
| `verdict`, `score` | text, number | The filter result (section 14) |
| `reasons` | text | The reason codes of the filters: at most 16 codes of `[a-z0-9_]` (1 to 64 characters each), one space between |
| `envelope_from` | text | The MAIL FROM of an inbound message |
| `delivered_to` | relation `addresses` | The address through which this copy came (nullable) |
| `sent_by` | relation `users` | The user who sent an `out` message, or wrote a `draft` |
| `html`, `html_version` | file, int | The sanitized HTML cache (section 10.5) |
| `body_text`, `attachment_text` | text | The extracted text for search (section 10.6) |
| `search` | 1d index | `fields: ['subject', 'from_address', 'from_name', 'to_text', 'body_text', 'attachment_text']`, `analyzer: 'words'` |

Indexes: (`mailbox`, `message_id`); (`thread`, `date`); (`mailbox`, `received_at`); `raw`.

## 10. Storage of a message

### 10.1 The raw blob **[hard]**

- The raw blob is the bytes that the client or the sending server gave, with a block of trace headers at the top that the package adds at receipt: `Return-Path`, `Received` (one line for this hop), and `Authentication-Results` with the `authserv-id` `pkg.mailproto.hostname`.
- The trace block is the same for each recipient of one SMTP transaction, so all copies of one inbound message share **one** blob. The address of each copy is the index field `delivered_to`, not a header (ruling 3).
- An `Authentication-Results` header of the received bytes that has our `authserv-id` is removed before the store (RFC 8601, section 5). This is the only change of received bytes (ruling 4).
- The store is the files service of 1e-2 through `PackageContext::files()` (dav-1b): the bytes stream to a temp file with their SHA-256, and two equal byte strings keep one blob. Each index row has its own `_files` record; a copy for another mailbox is `duplicate(record)` (dav spec section 8.3), so no bytes are copied.
- A sent message: the blob is the bytes that go to the transport, DKIM signature included (section 16.7). A draft: the bytes that the package built or that the client appended.
- A blob is never changed. A changed draft is a new blob and a new index row; the old row is deleted.

### 10.2 The part list **[hard]**

`mail-parser` gives the MIME tree with the byte offsets of each part. The package writes one entry for each leaf part and each `message/rfc822` part, in the order of the tree, at most `maxIndexedParts` (default 256) entries:

```json
{ "id": "1.2", "type": "text/html", "charset": "utf-8", "encoding": "quoted-printable",
  "disposition": "inline", "name": null, "cid": "img1@x", "size": 18342,
  "header": [1203, 211], "body": [1414, 24310] }
```

- `id` is the IMAP part number (RFC 3501, section 6.4.5).
- `header` and `body` are the byte offset and the length inside the raw blob. `body` is the encoded body of the part, so `BODY[1.2]` of IMAP is exactly that range.
- `size` is the decoded size, an estimate for base64 (three quarters of the encoded length, less the line ends).
- A message with more parts than the limit keeps the first `maxIndexedParts`. The raw blob keeps all, and IMAP FETCH of a later part reads the raw message again (section 18.6).
- A part that `mail-parser` cannot parse is one entry of type `application/octet-stream` that covers its bytes.

### 10.3 Reads

- `GET /api/mailproto/messages/<id>/parts/<part id>` reads the `body` range of the blob through `files().open(record, range)`, decodes the transfer encoding and, for text, the charset to UTF-8. It streams the answer with the part's type. The rule of the row decides access: a user who cannot read the row gets 404.
- An attachment answer has `Content-Disposition: attachment`, `X-Content-Type-Options: nosniff` and the sandbox CSP of 1e-2 (section 6.3 of 1e). HTML and SVG parts are never inline.
- `GET /api/mailproto/messages/<id>/raw` gives the raw blob (for "show original" and export).
- A part with the verdict `virus` gives 403 `mail_part_blocked`.

### 10.4 The index at receipt

The package parses the message one time, in `spawn_blocking`, and writes the index fields of section 9.4. A message that does not parse at all is stored with the headers it could read, one part that covers the body, and the verdict of the filters. Nothing is dropped because it does not parse (ruling 5).

### 10.5 The HTML cache

- The first read of `GET /api/mailproto/messages/<id>/html` sanitizes the HTML body (the first `text/html` part of the main alternative), and writes it as a file in the field `html`, with `html_version` = the sanitizer version. The write uses `system()` (section 15.1).
- A later read with the same `html_version` serves the file. A new sanitizer version makes the cache again at the next read.
- The sanitizer is `ammonia` (MIT or Apache-2.0) with a fixed policy: tables and inline styles of common elements are kept; scripts, forms, frames, event attributes and unsafe URL schemes go. `cid:` URLs become `/api/mailproto/messages/<id>/parts/<part id>` links. An external image URL is kept as `data-src` and is not loaded by the answer; the app decides about remote images (tinycld's image proxy is app work, section 2).
- The answer has `Content-Security-Policy: sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'` and `X-Content-Type-Options: nosniff`.
- Copies of one message in many mailboxes make the same sanitized bytes, so the files store keeps one blob of it.

### 10.6 Search

- `body_text` is the text of the main body: the `text/plain` part, else the HTML part converted to text. `attachment_text` is the extracted text of each other part, joined with a blank line.
- Built-in extractors, in the server process: `text/plain` and the other `text/*` types that are not HTML, the HTML body (the sanitizer's text), and `message/rfc822` (its headers and body, one level).
- Built-in extractors, in the convert worker of `ferrobase-convert` (section 10.6.1): each type that omnidoc reads (`Format::from_mime` and `Format::valid_input`): PDF, DOCX, XLSX, XLS, PPTX, EPUB, RTF, HTML attachments, Markdown, CSV and TSV; and ODF (`odt`, `ods`, `odp`) once omnidoc reads it (section 10.6.1, the omnidoc work item).
- Other types go to the `mailproto.extract` registry when an entry exists for the type (section 23). An entry for a type replaces the built-in extractor of that type.
- The text of one message is cut at `maxIndexedTextBytes` (default 1 MiB) for each of the two fields, at a character boundary.
- The FTS index is the 1d index of `messages` (section 9.4). A search is a sync subscription with `search` on `mailproto/messages`, with the read rule of the row (1d, section 9). 1d has no rank; the app orders by `date` (1d, section 2).
- Extraction runs at receipt for small parts. A part above `extractInlineBytes` (default 2 MiB) is extracted by a package job after the commit, which updates the two fields with `system()`.

### 10.6.1 The extraction in the convert worker (omnidoc)

A document parser reads hostile input. So no attachment parser runs in the server process (ruling 17). The package has no worker, no subcommand and no sandbox code of its own: the text comes from the convert worker of the core crate `ferrobase-convert`, through `cx.convert()` (owner answer of 2026-12-21, Q3; section 34, mail-2). This section replaces the first design (a worker of the package, the hidden subcommand `__mail-extract`, its own rlimits and seccomp filter, `extract.processes` and `extract.maxMemoryMb`).

- **The parser.** omnidoc (MIT; `github.com/nathanstitt/omnidoc`), the owner's Rust document toolkit. It has its own PDF interpreter, no native bindings and no copyleft dependencies, and no `unsafe` code of its own. omnidoc degrades and does not fail: a page that it cannot read is skipped, and the text of the rest is kept.
- **ODF.** ODF text extraction (`odt`, `ods`, `odp`) is in omnidoc itself (omnidoc-odf, section 34). Ferrobase has no ODF reader of its own.
- **How Ferrobase depends on it.** The omnidoc crates have the version `0.0.0` in their workspace, so a version range cannot pin them. The workspace `Cargo.toml` has a git dependency on `https://github.com/nathanstitt/omnidoc` pinned by a full commit id (`rev = "95d2972411061d3ce15209ec3fba8be15a0b155b"`, which holds the ODF merge `f853bdf3`). When omnidoc 2.0 is released, the pin moves to the commit of the `v2.0` tag, or to an exact crates.io version (`=x.y.z`). `Cargo.lock` records it. A `deny.toml` that is added later must allow this one git source. An upgrade is a change of the `rev` in one place, with the extraction tests.
- **The call.** The mail adapter maps the MIME type of a part to an omnidoc format name with a static table of 14 types (`pdf`, `docx`, `xlsx`, `xls`, `pptx`, `epub`, `rtf`, `html`, `md`, `csv`, `tsv`, `odt`, `ods`, `odp`). A type that the table does not have is not sent. A part above `extract.maxInputBytes` (default 16 MiB, decoded) is not sent. The call is `PackageConvert::text_background(bytes, format, timeout)`.
- **The pools.** The convert service has two pools: the foreground pool (`convert.workers`, the calls of apps) and the background pool (`convert.backgroundWorkers`, default 1, range 1 to 64). Each org has one background gate, so one background call of an org runs at a time. A background call never waits: a full pool or a busy org gate is `Busy` at once. The mail job then leaves `attachment_text` null and waits for `background_freed()`, a counter that rises when a place is free, then tries again. No text is lost.
- **The sandbox.** The worker is the convert worker, with its limits: `convert.memoryMb` (1,024 MiB) and `convert.cpuMs`, the read limit (Landlock) and the seccomp deny list on Linux. The deny list has the network calls, the signals to other processes, the access to other processes and the rarely used kernel calls of plan mail-2, ruling 22. The worker starts in its own process group. On macOS (development only) there is no memory limit, no read limit and no seccomp filter; the README says so.
- **The limits of a call.** omnidoc has no cancellation, so the kill of the worker is the only stop. The wall time of one call is `min(extract.timeout, convert.timeoutMs)` (`extract.timeout`, default 20 s): the convert service kills the worker then. The text is cut at `maxIndexedTextBytes`, at a character boundary.
- **The result.** The text, as UTF-8. A failure gives no text for that part, one `debug` line `mail_extract_failed` with the type and the reason kind (`timeout`, `output`, `crash`, `refused`), and `''` in the field, so the part does not run again at each start. The extraction never fails a delivery.
- **The registry.** `mailproto.extract` is called first for each other part (limit 10 s, the most that the core allows; input `{ type, name, size, bytes }`). A result `{ text }` wins over the built-in extractor of that type.
- **When.** Worker extraction always runs in the package job after the commit (section 10.6), never in an SMTP or IMAP session.

### 10.7 Quota

- Each mailbox has `quota_bytes` (null: `pkg.mailproto.defaultQuotaMb`; 0: no quota) and `used_bytes`. `used_bytes` is the sum of `size` of the mailbox's messages. The package changes it in the same transaction as each insert or delete of a `messages` row (ruling 6).
- A copy in each of three mailboxes counts three times, one in each mailbox, although the blob is stored one time. The quota is a promise to the mailbox, not a count of disk bytes (ruling 7).
- A delete of a message by one member frees its bytes at once (ruling 26). A draft counts in the quota of its mailbox.
- **Inbound SMTP.** At RCPT, a mailbox whose `used_bytes` is at or above `quota_bytes` gives `452 4.2.2 Mailbox full`. A message with a `SIZE` parameter that is larger than the space left also gives `452 4.2.2`. A mailbox below its quota takes a message that puts it above (a grace of one message), so a DATA reply never differs between recipients.
- **Webhook inbound.** A full mailbox gets no copy, and the webhook answer names the recipient (section 13.3).
- **IMAP APPEND, COPY, MOVE into another mailbox, submission (the Sent copy), web send and drafts.** Over the quota: IMAP `NO [OVERQUOTA]` (RFC 9208), SMTP `552 5.2.2`, HTTP 507 `mail_quota_exceeded`. A send over the quota is refused before the queue, because the Sent copy is part of the send.
- IMAP `GETQUOTAROOT` gives the mailbox's root with `STORAGE` in KiB (section 18.1).

## 11. Addresses and routing

### 11.1 Resolution of one recipient

For a recipient `local@domain` (the local part in lower case, the domain in lower case and punycode):

1. `domain` must be a row of `mailproto/domains` with `inbound = true`. Else the address is not ours (`550 5.7.1 Relay access denied` on port 25).
2. An `addresses` row of (`local`, `domain`) gives its mailbox or group.
3. Else, when `local` has the separator `pkg.mailproto.plusSeparator` (default `+`), the part before the first separator is tried in step 2. The tag is kept in the index for the app (`delivered_to` is the base address).
4. Else the catch-all row (`*`, `domain`) gives its mailbox or group.
5. Else the address is unknown: `550 5.1.1 No such user`.

- `postmaster@<domain>` and `abuse@<domain>` resolve for each domain. When no row exists, they go to each admin's personal mailbox (RFC 5321, section 4.5.1; RFC 2142).
- A lookup that fails (a database error) gives `451 4.3.0` and the sender tries again.

### 11.2 Groups

- A group address resolves to the personal mailbox of each member of the group. A member with no personal mailbox is skipped.
- A group with no member that can receive is unknown (`550 5.1.1`), as tinycld (`mail/server/smtp_inbound_server.go:236-241`).
- One mailbox that two recipients of one transaction reach stores one copy. Its `delivered_to` is the first address in RCPT order.
- A group cannot send: no identity can name a group address.

### 11.3 Coverage and profiles

- Each user who is not a guest has a `profiles` row with an `email_name` and a personal mailbox, made by the package. `email_name` starts as the local part of the user's email, else the username, made unique with a number.
- A domain's `coverage` decides who gets `<email_name>@<domain>` automatically: `everyone`, the members of `domain_groups`, or nobody (`manual`). These rows have `source = 'rule'`.
- The **reconciler** makes and removes the profiles and the `rule` addresses. It runs at start, every hour, after a change of a `domains`, `domain_groups` row or of a core `users`, `user_groups` or `group_members` row (through `follow()`), and at the first sign-in of a user to IMAP or submission. A new user gets a run at once (ruling 11). A `manual` row is never removed by the reconciler.
- A change of `email_name` by an admin moves the user's `rule` addresses and keeps the old address as a `manual` address of the same mailbox, so mail to it still arrives (as tinycld `username_follow.go`).
- **The offboard of a deleted user** (core 1c spec, section 6c; plan `docs/plans/2026-12-22-offboard.md`, D6). `Mail::offboard` is a Rust offboard step. It runs in the transaction of the delete, before the user row becomes deleted. It reads with bound SQL through its `OffboardContext` and writes all its ops in one call, after all its checks:
  - It deletes the leaver's identities, and each identity (of any user) that sends from the leaver's personal mailbox or with one of its addresses.
  - Transfer mode: it moves each `rule` address of the leaver's personal mailbox to the personal mailbox of the new owner as a `manual` row (`source = 'manual'`) that keeps its closed state, so new mail to an open address goes to the new owner, and the reconciler never changes it or gives its name to another user. The new owner's own `rule` address, profile and default identity do not change. When the new owner is a guest or has no personal mailbox, it closes the `rule` addresses as Keep mode does (lane mail-gaps, G226). Keep mode: it closes them (below).
  - Transfer mode: it moves each `manual` address of the leaver's personal mailbox to the personal mailbox of the new owner, so new mail goes to the new owner. Keep mode (also each self-delete): it closes each `rule` and `manual` address of the personal mailbox (`closed = true`, `source = 'manual'`, same mailbox), so inbound mail to them is refused as an unknown address; it deletes none, so no message is rewritten (lane mail-gaps, G226).
  - Transfer mode: it gives the new owner a direct `owner` row of each shared mailbox whose only owner is the leaver (it changes a direct row of the new owner to `owner`; it never changes a group row). The owner count is that of the reconciler: a group owner row counts, an owner row of a guest or of a deleted user does not. Keep mode: no change; the reconciler then writes `mail_shared_no_owner`.
  - It refuses (`offboard_refused`) a new owner who is a guest with the reason `mail_target_guest`, but only when the guest would get an address or a mailbox. It refuses a new owner with no personal mailbox with the reason `mail_target_no_mailbox`, but only when `manual` addresses must move. A `rule` address alone causes no refusal: it is closed (lane mail-gaps, G226). A refusal rolls back the whole delete.
  - The old mail of the personal mailbox stays, and nobody gets access to it: the step adds no member row to the personal mailbox.
  - Its counts (only the keys that are not zero): `addressesMoved` (the moved `manual` and `rule` addresses), `addressesClosed` (the closed `manual` and `rule` addresses; the step deletes no address), `identitiesDeleted`, `mailboxesHandedOver`. A dry run gives the same counts and changes nothing.
  - A seed delete runs no Rust step (the seed run starts no Rust package), so the purge removes the rows of mail by their `onDelete` action.
- **Rule terms of a deleted user.** A deleted user's role is the empty text, and `aMailUser` is "not a guest, and a role that is not empty". `identities.read` and `identities.delete` are `and(eq(row.user, user.id), aMailUser())`; the `read` of `domains`, `domain_groups` and `addresses` is `aMailUser`. So a deleted user and a guest read no identity (also not one that the server wrote for them), no domain, no domain group and no address. The term in `identities.delete` is defense in depth: the read term already hides the row. A live user reads as before.
- A deleted user (core 1c spec, section 6a): the user row stays in the state "deleted", and the rows of the package that name the user stay, except what the offboard step above changes: the profile, the personal mailbox, its owner row and the mail. The reconciler makes no profile and no personal mailbox for the user, closes its `rule` addresses (they keep their names; lane mail-gaps, G226), clears the `email_name` of its profile, and does not count its owner rows as owners (section 11.3, ruling 10: when a shared mailbox has no other owner, it writes `mail_shared_no_owner`). Only a seed purge removes the user row; the personal mailbox, its messages and its rows then go by `onDelete: cascade` from `mailboxes.owner`, and the blobs go at the next file trim. Shared mailboxes keep their messages.
- **Drafts of an author who left.** A draft belongs to its mailbox, not to its author (section 9.1). When the author leaves the mailbox, becomes a `reader` or becomes a guest, the draft stays: the other members read it, and each writer can change, replace or send it. When the author is deleted (core 1c spec, section 6a), the draft stays, and `sent_by` keeps the id of the deleted user; when a seed purges the user row, `sent_by` becomes null and the draft stays. A deleted user reads and writes no draft, as a guest: core ends its sessions, and its stored role is the empty text, which the rules refuse. The reconciler deletes no draft.

## 12. Inbound SMTP (port 25)

### 12.1 The session

- `smtp-proto` parses the commands and writes the replies. The session is the package's state machine.
- Greeting: `220 <hostname> ESMTP`. EHLO answers `PIPELINING`, `SIZE <maxMessageBytes>`, `8BITMIME`, `SMTPUTF8`, `ENHANCEDSTATUSCODES`, `CHUNKING`, and `STARTTLS` before TLS. No `AUTH` on port 25.
- The HELO or EHLO name is kept for SPF. A bad syntax gives `501 5.5.4`.
- At most `maxRecipients` (default 100) RCPT in one transaction: then `452 4.5.3`.
- DATA and BDAT stream to a temp file through the files handle. Over `maxMessageBytes` (default 25 MiB, the value of tinycld: `mail/server/smtp_inbound_server.go:92`): `552 5.3.4`, and the bytes are dropped.
- More than `maxReceivedHeaders` (default 100) `Received` headers: `554 5.4.6` (a mail loop; RFC 5321, section 6.3).
- Idle limit `smtpIdle` (default 5 minutes, RFC 5321, section 4.5.3.2): `421 4.4.2` and close.
- At the stop of the package, an idle session gets `421 4.3.2` and a session in DATA gets the same when its DATA ends.

### 12.2 TLS on port 25

- STARTTLS is offered and not required. A public MX must accept plain text (RFC 3207, section 4), and most senders upgrade.
- The certificate is that of the client's server name, else of `pkg.mailproto.hostname` (section 8.3).
- The TLS version and cipher go into the `Received` line (`with ESMTPS`).

### 12.3 DNSBL

- `pkg.mailproto.dnsbl.zones` lists the DNSBL zones (default empty: public resolvers are often blocked by DNSBL operators, and a zone often needs an agreement). For each zone the package looks up the reversed client address below the zone, before the first RCPT reply.
- `pkg.mailproto.dnsbl.action`: `reject` (default) or `score`. `reject` gives `550 5.7.1 Client address listed by <zone>` to each RCPT, except `postmaster@` and `abuse@`. `score` adds `dnsbl.score` (default 5) to the built-in filter's score.
- A lookup that fails or times out counts as "not listed", with one `debug` line.

### 12.4 Auth results

At the end of DATA, `mail-auth` checks the message with the client address, the HELO name, the MAIL FROM and the raw bytes:

| Check | Result stored | Notes |
|---|---|---|
| SPF (RFC 7208) | `spf.result` (`pass`, `fail`, `softfail`, `neutral`, `none`, `temperror`, `permerror`), `spf.domain` | Of MAIL FROM, else of HELO |
| DKIM (RFC 6376) | `dkim`: a list of `{ result, domain, selector }`, at most 10 signatures | Each signature checked; above 10, the rest are `neutral` |
| DMARC (RFC 7489) | `dmarc.result`, `dmarc.policy` (`none`, `quarantine`, `reject`), `dmarc.domain`, `dmarc.aligned` (`spf`, `dkim`, both, none) | The `From` domain |
| ARC (RFC 8617) | `arc.result` (`pass`, `fail`, `none`), `arc.sealers` (the `d=` of each valid ARC set) | Read only; the package does not seal |
| iprev | `iprev.result`, `iprev.name` | The reverse name of the client, checked forward |

- The results go into the `auth` field of each index row and into the `Authentication-Results` header of the trace block.
- **The DMARC action.** A DMARC `fail` with `p=reject`: `550 5.7.1` when `pkg.mailproto.dmarcReject` is `reject` (default), else the verdict `junk`. With `p=quarantine`: the verdict `junk`. The built-in filter applies it (section 14.1).
- **ARC override.** A DMARC `fail` with an ARC `pass` whose newest sealer is in `pkg.mailproto.arcTrustedSealers` (default empty) is treated as `pass` for the action. The `auth` field records `dmarc.override: "arc"`. This saves mailing lists and forwarders that the operator trusts.

### 12.5 The end of DATA

1. Auth results (section 12.4).
2. The filter chain (section 14). `reject` answers `550 5.7.1` (or the code of the filter); `tempfail` answers `451 4.7.1`; `discard` answers `250` and stores nothing (logged).
3. The delivery (section 15), one transaction for each target mailbox.
4. All copies stored: `250 2.0.0 Ok <id>`. A storage failure of any copy: `451 4.3.0`, and the stored copies stay; a retry is safe because a copy whose mailbox has the same `message_id` and the same blob hash is skipped (section 15.2).

The package never sends a bounce for a message that it accepted (no backscatter). A refusal is always an SMTP reply in the session.

### 12.6 DNS

- The package has a trait `Dns` with `mx`, `a`, `aaaa`, `txt`, `ptr` and `tlsa` lookups. The production value is `hickory-resolver` with the system configuration or `pkg.mailproto.dns.servers`. Tests use a fake with a fixed table (section 28).
- `mail-auth` must take its lookups from this trait. The first task of mail-3 is a spike that checks this (section 32, risk 1); when it cannot, the vendored `mail-auth` gets a resolver seam.
- DANE (section 16.4) needs a resolver that checks DNSSEC. `hickory-resolver` with its DNSSEC feature does this when `outboundDane` is on.

## 13. Inbound by provider webhook

### 13.1 The mode

`pkg.mailproto.inbound = webhook` turns the webhook route on. The MX of the domains then points at the provider. The port-25 listener can still be bound (both modes work at one time when the operator binds it).

### 13.2 Authentication of a webhook **[hard]**

- The route is `POST /api/mailproto/webhooks/<provider>/inbound` (and `/events` for delivery events, section 16.6). The URL holds no secret.
- Each provider has a verifier in the transport interface (`verify_webhook(headers, body) -> Result<(), WebhookRefusal>`). A provider that signs its webhooks (an HMAC or a public key signature over the body and a time stamp) is checked by its signature, with a time window of 5 minutes and the event id kept in `_mailproto_webhook_events` against replays.
- **Postmark does not sign its webhooks.** It can send HTTP Basic credentials that the receiver chooses. The package sets them through the Postmark webhook API (`HttpAuth`), with the user name `ferrobase` and a random 32-byte secret (`pkg.mailproto.postmark.webhookSecret`, made by the package when it is not set). The route checks the `Authorization` header with a constant-time compare. It is a shared secret in a header, over TLS, never in a URL (ruling 14). `pkg.mailproto.postmark.webhookSources` can also list the source address ranges that the route accepts (default empty: each address).
- A refused webhook gets 401 with no body text. Each refusal is one `warn` line `mail_webhook_refused` with the provider and the reason kind.
- The core transport rule applies: the route needs TLS, loopback or a trusted proxy (dav spec, section 7.2).

### 13.3 The message

- Postmark's inbound JSON must carry the raw message (`RawEmail`; the package turns this option on through the Postmark server API when it configures the domain). A payload with no raw message is refused with 422 `mail_webhook_no_raw`.
- The recipients are the envelope recipients of the payload (`OriginalRecipient`, else the `To` and `Cc` addresses), as tinycld does (`mail/README.md:252`).
- SPF needs the address of the sending host. The provider's own newest `Received` header gives it, and the HELO name; the package trusts this header because the webhook is authenticated. When it is missing, `spf.result` is `none`. DKIM, DMARC and ARC are checked on the raw bytes as in section 12.4 (ruling 15).
- The filter chain runs. `reject` cannot refuse a message that the provider already accepted: the copy is stored with the verdict `junk` (or not stored for `discard`).
- **Answers.** All copies stored: 200. No recipient known: 403 with the list of unknown recipients, so Postmark does not retry and bounces (tinycld behaviour, `mail/README.md:252`). A storage failure: 500, and the provider retries; a retry skips the copies that are stored (section 15.2). Some copies stored and others refused (unknown, full): 200 with the list.
- The body limit of the route is `maxMessageBytes` plus 40 % (base64 and JSON).

## 14. Filters

### 14.1 The chain

The chain runs in this order. Each step can end the chain.

1. **Built-in filter.** It reads the auth results, the DNSBL result and these heuristics: no `Date`, no `Message-ID`, a `From` with one of our domains that fails DMARC, a display name that holds an address of another domain, an executable attachment type (`.exe`, `.scr`, `.js`, `.vbs`, `.bat`, `.cmd`, `.com`, `.pif`, `.jar`, `.msi`, `.lnk`, `.iso` with an executable inside is not opened), more than 50 recipients in `To` and `Cc`, a body that is only a link to an IP address. Each heuristic adds a fixed score. It applies the DMARC action of section 12.4.
2. **ClamAV** (when `pkg.mailproto.clamav.address` is set: `tcp://host:port` or `unix:/path`). The raw bytes go to `clamd` with `INSTREAM`. A virus: verdict `reject` (`554 5.7.1 Virus found`) on port 25; on the webhook path, the copy is stored with the verdict `virus` and its parts are blocked (section 10.3). A clamd failure: `pkg.mailproto.clamav.onError` (`tempfail`, the default, or `accept`).
3. **rspamd** (when `pkg.mailproto.rspamd.url` is set). `POST /checkv2` with the raw bytes and the headers `IP`, `Helo`, `From`, `Rcpt`, `Hostname`, and `Password` from the secret. rspamd's action maps: `reject` to `reject`, `soft reject` to `tempfail`, `add header` and `rewrite subject` to `junk`, `greylist` to `tempfail`, `no action` to no change. Its score replaces the built-in score. A failure: `pkg.mailproto.rspamd.onError` (`accept`, the default, or `tempfail`).
4. **The `mailproto.filters` registry** (section 23.1). Each entry runs in the order of the catalogue. An entry's verdict replaces the verdict before it, except that it cannot turn a `virus` result into `accept`.

- The final score above `pkg.mailproto.junkScore` (default 6) is the verdict `junk`; above `pkg.mailproto.rejectScore` (default 15) is `reject`.
- `junk` puts the copy in the `junk` folder of its mailbox, with `seen = false`.
- The verdict, the score and the reasons (at most 16 short codes) are stored on the index row, so the app and its rules can read them.

### 14.2 Times

Each step has a time limit: the built-in filter none (it does no I/O), ClamAV `clamav.timeout` (default 30 s), rspamd `rspamd.timeout` (default 15 s), each registry call 5 s. The SMTP client waits during the chain; the total stays below the 10 minutes that RFC 5321, section 4.5.3.2 gives the DATA end.

## 15. Delivery

### 15.1 Who writes

- Delivery writes with `system()` (dav spec, section 8.2): the package's own access logic decided the target mailboxes from the addresses table, so no user rule applies. Each `system()` call has a comment that says what is skipped and why (ruling 12).
- A user's own action (an IMAP flag change, a move, a draft save, a send) writes with `as_user(user)`, so the rules of the collections decide.

### 15.2 One copy

In one transaction for each target mailbox:

1. **Duplicate check.** A row of the mailbox with the same `message_id` and the same raw blob hash: skip this copy (a retried webhook or SMTP session). A draft is compared only with the drafts of the mailbox (of any author); a copy that is not a draft only with rows that are not drafts.
2. **Thread.** A draft gets no thread (it gets one at the send, section 16.10). For each other copy: `In-Reply-To` finds a message of the mailbox with that `message_id` (never a draft): its thread. Else the `References` ids from newest to oldest. Else, for a subject with a reply or forward prefix (`Re:`, `Fwd:`, `Fw:`, `AW:`, `WG:`, `SV:`, `Antw:` and the bracketed list forms), the newest thread of the mailbox with the same normalized subject and a `latest_at` within `threadSubjectDays` (default 60). Else a new thread. This is the tinycld order (`mail/server/store.go:30`; `mail/README.md:235-242`) with a time window added (ruling 16).
3. **Index row** (section 9.4), `used_bytes` and `message_count` of the mailbox (section 10.7).
4. **State row**: one row for the copy, shared by the members of the mailbox, with the folder `inbox` of the mailbox (or `junk` for the verdict `junk`) and `seen = false`. A sent copy gets the folder `sent` and `seen = true`. A draft gets the folder `drafts` and no thread (its `messages` row keeps the author in `sent_by`). The number of rows does not grow with the number of members (section 32, risk 9).
5. **Thread row**: `latest_at`, `message_count`, `snippet`, `participants`, `has_attachments`, `latest_subject`, `senders` (lane mail-gaps, G221); and the one `thread_states` row of the thread (section 15.4). A draft writes neither.

### 15.3 After the commit

The work after the commit is durable and runs at least once (controller ruling of 2026-12-18; plan mail-3, ruling 24; section 34). The transaction of the copies also writes one `_mailproto_after_commit` row for each piece of work. A task of the package runs the rows after the reply, and at each start runs the rows that remain. A crash after a call and before the delete of its row runs that call again, so each receiver must accept a repeat.

- The `mailproto.delivered` registry (section 23.2) with the message id and the mailbox. A failure is logged and does not undo the delivery.
- The iTIP hand-off (section 22.1).
- The push batch (section 22.2).
- The IDLE wake-up (section 18.8) comes from `follow()`, so a write by any path wakes the sessions. It has no row.

### 15.4 Thread summaries

`thread_states` is derived from the shared `states` (ruling 8): one summary for each thread, the same for each member of the mailbox. A draft is in no summary. A package task follows the changes of `states` (`follow()`) and computes the summary again for each thread that a batch touched, in one `system()` write for each batch. The web app sees the summary after the state change by the time of one batch (milliseconds). A state change through the package itself updates the summary in the same transaction.

- Each path that deletes a state row (the delete of a message) computes the summary of its thread in the same transaction. So the task ignores a deleted state row: it is not a reason for a full pass.
- A new member of a mailbox needs no rows: the state is shared, so the member reads the existing rows at once. A member who leaves loses them at once through the rules. There is no backfill (section 34).

## 16. Outbound

### 16.1 The transport interface

```rust
pub trait Transport: Send + Sync {
    fn kind(&self) -> TransportKind;                    // Direct, Relay, Postmark
    fn signs_dkim(&self) -> bool;                       // false for Postmark: it signs
    fn deliver(&self, job: DeliveryJob) -> BoxFuture<'_, DeliveryOutcome>;
    fn verify_webhook(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookRefusal>;
    fn parse_events(&self, body: &[u8]) -> Result<Vec<DeliveryEvent>, WebhookRefusal>;
    fn domain_records(&self, domain: &str) -> BoxFuture<'_, Result<Vec<DnsRecord>, TransportError>>;
}
```

- `DeliveryJob` has the queue id, the sender, the recipients of one destination (direct: one domain; relay and Postmark: all), and the blob.
- `DeliveryOutcome` has one result for each recipient: `Delivered { code }`, `Deferred { code, text }`, `Bounced { code, text }`, or `Accepted { provider_id }` for a provider that reports later.
- One transport for each deployment (`pkg.mailproto.outbound`). The choice applies at a restart.

### 16.2 The queue

- Each send (web, submission, a registry, an iTIP message, a DSN) puts one `_mailproto_queue` row and one `_mailproto_queue_rcpts` row for each recipient, in the transaction that stores the Sent copy. So a message is never sent without its Sent copy, and never lost after the client got `250` (ruling 18).
- The queue worker is one task of the package instance. It takes the due recipients (`status = 'queued' or 'deferred'`, `next_at <= now`), groups them by domain (direct) or takes them all (relay, Postmark), and calls the transport.
- **Concurrency.** At most `queue.concurrency` (default 8) deliveries at one time, and at most `queue.perDomain` (default 2) for one domain.
- **Backoff.** After a deferral the next attempt is at 1, 5, 15 and 30 minutes, then each hour, then each 4 hours after 12 hours (fixed steps; no random jitter, so tests are exact).
- **Delay warning.** A recipient still deferred after `queue.warnAfter` (default 4 h) gets one warning DSN to the sender (section 16.8).
- **End.** A recipient still deferred at `queue.lifetime` (default 5 days) bounces with `5.4.7` and a DSN.
- Each change of a recipient writes its `deliveries` row (`queued`, `deferred`, `sent`, `bounced`), so the web app sees the state through sync.
- A queue row with no recipient left is deleted with its recipients. The blob stays while the Sent copy refers to it.
- At start, the worker takes the rows that a crash left in `sending` back to `deferred` with `next_at = now`. A recipient can then get the message two times (section 32, risk 7).

### 16.3 Direct to MX

1. **MX.** The `Dns` trait gives the MX records of the domain. They are sorted by preference; records of the same preference are tried in a random order in production and in a fixed order in tests (the order source is a trait). No MX: the A and AAAA records of the domain (RFC 5321, section 5.1). A null MX (`0 .`, RFC 7505): bounce `5.1.10`.
2. **Policy.** The MTA-STS policy and the DANE records of the domain decide the TLS rule (section 16.4).
3. **Connection.** For each host in order, each address (IPv6 first when the host has one, then IPv4), on port 25, with the time limits of RFC 5321, section 4.5.3.2. The EHLO name is `pkg.mailproto.hostname`. The source address can be set (`outboundBind4`, `outboundBind6`).
4. **SMTP.** `lettre`'s low-level `AsyncSmtpConnection` (one connection for each delivery job) sends EHLO, STARTTLS, MAIL FROM, one RCPT for each recipient (each reply kept), DATA and the blob bytes. The high-level `send` of `lettre` stops at the first refused recipient, so it is not used here (section 32, risk 3).
5. **Results.** `2xx` at DATA end: `Delivered` for each accepted recipient. A `5xx` at RCPT: `Bounced` for that recipient. A `4xx`, a network failure or a time-out: `Deferred`, and the next MX host is tried in the same job; when no host is left, the recipients wait for the next attempt.

### 16.4 Outbound TLS

| Case | Rule |
|---|---|
| The domain has a valid MTA-STS policy in `enforce` mode | The MX host must match a policy `mx` pattern; STARTTLS is required; the certificate must chain to the webpki roots and name the MX host. A failure defers the recipient |
| The domain has an MTA-STS policy in `testing` mode | As with no policy; a failure is a `warn` line `mail_mta_sts_testing_fail` |
| `outboundDane = true`, and the MX host has TLSA records that DNSSEC proved (RFC 7672) | STARTTLS required; the certificate must match a TLSA record (`DANE-EE` or `DANE-TA`). DANE wins over MTA-STS (RFC 8461, section 2) |
| No policy | Opportunistic STARTTLS with no certificate check (RFC 7435). A failed handshake falls back to plain text on a new connection |

- The MTA-STS policy is found by the TXT record `_mta-sts.<domain>` and fetched from `https://mta-sts.<domain>/.well-known/mta-sts.txt` with no redirect, a 64 KiB limit and a 10 s limit (RFC 8461, section 3.3). It is cached in `_mailproto_mta_sts` for its `max_age` (at most one year). A new `id` in the TXT record fetches it again.
- A fetch failure with a cached, unexpired policy uses the cached policy. With no cache, it is "no policy".

### 16.5 The smarthost relay

- `pkg.mailproto.outbound = relay` sends each queue job to one relay through `ferrobase-mail`'s `SmtpSender` (`crates/ferrobase-mail/src/smtp.rs:268-344`).
- `ferrobase-mail` gains `SmtpSender::send_raw(lane, envelope, bytes) -> Result<RawOutcome, SendError>`, which sends stored bytes with an explicit envelope and gives a result for each recipient. The message builder is not used for this path. The sender's rules stay: TLS required (`starttls` or `tls`; `none` only on loopback), checked certificates, the permit pool, no secret in a log line (`smtp.rs:1-13`).
- The keys are the package's own: `pkg.mailproto.relay.host`, `.port`, `.security`, `.username`, the secret `pkg.mailproto.relay.password`, `.pool`, `.timeoutSeconds`. The core `mail.smtp.*` keys of 1e-3 stay for the mail of auth and of `mail.send` (ruling 19).
- The package signs with DKIM before the relay (section 16.7).

### 16.6 Postmark

- `pkg.mailproto.outbound = postmark` sends each queue job with the Postmark API (`POST /email`), with the server token `pkg.mailproto.postmark.serverToken`. The package converts the stored raw message to Postmark's JSON: `From`, `To`, `Cc`, `Bcc` (from the envelope), `Subject`, `TextBody`, `HtmlBody`, `ReplyTo`, `Headers` (`Message-ID`, `In-Reply-To`, `References`, and each `X-` header), `Attachments` (base64, with `ContentID` for inline parts), and `MessageStream`.
- Postmark builds and signs the bytes that it sends. So the bytes that a recipient gets are not the stored Sent copy (ruling 20).
- The answer's `MessageID` is the `provider_id` of each recipient (`Accepted`). An answer with an error code `300` (invalid email) or `406` (inactive recipient) bounces that recipient; a `429` or `5xx` defers the job.
- **Events.** `POST /api/mailproto/webhooks/postmark/events` takes the Delivery, Bounce and SpamComplaint webhooks (credentials of section 13.2). A Delivery sets the recipient's `deliveries` row to `delivered`. A Bounce sets `bounced` with a class (`hard` or `soft` from Postmark's `Type`, as tinycld `bounce_classify.go`). A SpamComplaint sets `complaint`. A Delivery after a bounce or a complaint changes nothing (tinycld `mail/README.md:266`). The event id is kept against replays.
- **Domains.** `domain_records` reads the domain's DKIM and Return-Path records from the Postmark Domains API, so the admin sees Postmark's records (section 20.2).

### 16.7 DKIM signing

- Direct and relay transports sign each message with the `active` key of the domain of the `From` address. A message whose `From` domain has no active key is refused by the send gate (section 16.9).
- `mail-auth` signs with `rsa-sha256`, `c=relaxed/relaxed`, no `l=` tag, and these headers: `From` (two times: over-signed), `Reply-To`, `Subject`, `Date`, `To`, `Cc`, `Message-ID`, `In-Reply-To`, `References`, `MIME-Version`, `Content-Type`, `Content-Transfer-Encoding`, `List-Unsubscribe`.
- The `DKIM-Signature` header is put before the other headers, and the signed bytes are the stored Sent copy (section 10.1).
- Signing runs in `spawn_blocking`.

### 16.8 DSNs

- A bounce or a delay warning is an RFC 3464 report (`multipart/report; report-type=delivery-status`): a text part, the `message/delivery-status` part, and the headers of the original (`text/rfc822-headers`).
- The sender of each queue row is a local user, so a DSN is delivered **locally** into the sender's mailbox, in the folder `inbox`, from `MAILER-DAEMON@<hostname>`. A DSN never goes to an outside address (ruling 21).
- A DSN updates the `deliveries` row of the recipient too.

### 16.9 The send gate and containment

Each send path calls the gate before the queue (as tinycld: `mail/server/provider.go:35-42`; `mail/server/send_gate.go:53`). The gate refuses, with a reason that the sender sees:

| Check | Default | Refusal |
|---|---|---|
| Recipients of one message | at most `sendLimit.recipients` (100, `send_gate.go:27`) | `mail_too_many_recipients` |
| The `From` domain is `active` for outbound: MX, SPF and DKIM checks pass for this transport (section 20.2) | — | `mail_domain_not_verified`, with the records that fail |
| Recipients a user sent in the last hour | `sendLimit.userHour` (500) | `mail_send_limit` with `retryAfter` |
| Recipients a user sent in the last 24 hours | `sendLimit.userDay` (2,000) | `mail_send_limit` |
| Recipients the deployment sent since 00:00 UTC | `sendLimit.deploymentDay` (0: none; tinycld `mail.max_sends_per_day`, `send_gate.go:216`) | `mail_send_limit` |
| The `mailproto.beforeSend` registry (section 23.3) | — | its reason |
| A count that cannot be read | — | `mail_send_unavailable` (the gate fails closed, as tinycld) |

- The counts come from `_mailproto_send_log`, written in the transaction of the queue rows.
- **Containment** (as tinycld `sender_containment.go:38-118`). A task runs every 15 minutes over the window `containment.window` (default 24 h). When the window has at least `containment.minFailures` (5) hard bounces and complaints, and one user sent at least `containment.share` (80 %) of them, the package disables that user (`users().disable`, section 8.4), stops the user's queued recipients (`refused`), and pushes a notice to each owner and admin. `containment.enabled` (default true) turns it off. Soft bounces do not count.

### 16.10 Sends and drafts from the web app

- `POST /api/mailproto/send` `{ identity, to, cc, bcc, subject, text, html, attachments: [file ids], inReplyTo?: message id, draft?: message id }`. The caller must be a user session with the scope `write`.
- The route checks that the identity is the caller's and that the caller is a writer of the identity's mailbox (an `owner` or a `member`, not a guest). It does this check **at send time**, with the roles of that moment: a user who became a `reader` or a guest cannot send a draft, and each writer can send each draft of the mailbox (carry F2 of the S2 security review, for the send-route lane). With `draft`, the route also checks at send time that the row is a draft and that its mailbox is the identity's mailbox. Else the answer is 404, the same as for a draft that does not exist, and the draft stays. A draft has no author term, so this check is the only bind of the `draft` id to the caller. The identity check and this bind together make the caller a writer of the draft's mailbox, so that is not a separate check and needs no mutation check of its own. It builds the MIME message with the `lettre` builder (as 1e-3), adds `Message-ID` (`<32 hex>@<From domain>`), `Date`, `In-Reply-To` and `References` from the replied message, runs the gate, signs, stores the Sent copy (without `Bcc` in the bytes; the `Bcc` list is in the queue only), puts the queue rows, and deletes the draft. All in one transaction after the blob write.
- **The draft-to-sent transaction.** A draft is not changed into the sent message. The send inserts a new `out` row (the Sent copy, with its thread, its shared state row in `sent` and its `thread_states` row) and deletes the draft row and its state row, in the one transaction above. So a draft never has a thread, and no thread row or thread summary held the draft.
- `PUT /api/mailproto/drafts/<id>` with the same body stores a draft: a new blob, a new index row with `direction = 'draft'`, `sent_by` = the caller, no thread, and a state row in `drafts` of the mailbox, and the old draft row deleted. `POST /api/mailproto/drafts` makes the first one. At save time, the `PUT` runs the identity check of the send and checks that `<id>` is a draft and that the draft's mailbox is the mailbox of the body's identity (the two checks make the caller a writer of the draft's mailbox). So each writer of a mailbox can replace or send each draft of it. A `reader` or a user with no `members` row of the draft's mailbox, with an identity of another mailbox, gets 404, the same as for a draft that does not exist; so does a writer with an identity of another mailbox. A guest is a writer of no mailbox, so the identity check stops the guest first with 403 `mail_not_sender`. In each case the draft stays.
- The draft delete of the send and of a draft replace is a user delete: it needs a real actor (see the open item in section 34, mail-2).
- An attachment file id must be a file of the caller (1e-2 upload). The total size is at most `maxMessageBytes`.
- Answers: 200 `{ message, queued: n }`; 422 for a bad body; 403 `mail_not_sender`; 413 `too_large`; 429 or 403 from the gate; 507 `mail_quota_exceeded`.

## 17. Submission (465, 587)

- `submissions` (465) is implicit TLS. `submission` (587) offers STARTTLS and requires it before AUTH: `530 5.7.0 Must issue a STARTTLS command first`. A `/plain` loopback bind (dev, tests) allows AUTH with no TLS, as the core transport rule allows loopback.
- EHLO after TLS answers `AUTH PLAIN LOGIN`, `PIPELINING`, `SIZE`, `8BITMIME`, `SMTPUTF8`, `ENHANCEDSTATUSCODES`, `CHUNKING`.
- **AUTH** (section 19). A refusal: `535 5.7.8`. The throttle: `454 4.7.0` (temporary). A `reader`-only user can sign in but each MAIL FROM is refused.
- **MAIL FROM** must be an address that the user may send as: an address of a mailbox where the user is `owner` or `member`. Else `550 5.7.1 Sender address not allowed`. An empty MAIL FROM is refused. A failed lookup: `451 4.3.0`.
- **RCPT TO** needs AUTH (`530 5.7.0`) and MAIL FROM (`503 5.5.1`). At most `sendLimit.recipients`: `452 4.5.3`.
- **DATA.** The package parses the headers. The first `From` address must also be an address that the user may send as (`550 5.7.1 From address not allowed`). The package does not rewrite `From` (tinycld rewrites it, `mail/README.md:276`; ruling 22). It adds `Message-ID` and `Date` when they are missing, removes a `Bcc` header from the bytes it sends, then runs the gate, signs, stores the Sent copy and queues, as section 16.10. The reply comes after the queue commit: `250 2.0.0 Queued`.
- **The Sent copy and clients that append.** Many clients APPEND the sent message to `Sent` themselves. An APPEND into `sent` of a message whose `Message-ID` equals a Sent copy of the same user and mailbox from the last 10 minutes stores nothing new and answers with the existing UID (`APPENDUID`) (ruling 23).
- Idle limit `smtpIdle`. Size limit `maxMessageBytes`.

## 18. IMAP (993)

### 18.1 Capabilities

`IMAP4rev1`, `IDLE`, `MOVE`, `UIDPLUS`, `CONDSTORE`, `QRESYNC`, `ENABLE`, `LITERAL+`, `SPECIAL-USE`, `NAMESPACE`, `ID`, `UNSELECT`, `QUOTA`, `SASL-IR`, `AUTH=PLAIN`, `CHILDREN`. The list is cut to what `imap-codec` and `imap-next` support at plan time; the plan of mail-7 lists each one with its test. `IMAP4rev2` is not claimed in v1.

### 18.2 Sign-in and namespace

- `LOGIN` and `AUTHENTICATE PLAIN` through the Basic handle (section 19). Before TLS (on a `/plain` loopback bind only) the capability list has `LOGINDISABLED` unless the peer is loopback.
- A user with one mailbox sees its folders at the root (`INBOX`, `Sent`, …). A user with two or more sees the personal mailbox at the root and each other mailbox below its `name` (`Support/INBOX`), as tinycld (`mail/README.md:285`). The hierarchy separator is `/`.

### 18.3 Folders

- Each mailbox has six special folders, made by the package (the reconciler, and the store at the first delivery): `INBOX`, `Sent` (`\Sent`), `Drafts` (`\Drafts`), `Archive` (`\Archive`), `Junk` (`\Junk`), `Trash` (`\Trash`). The members of a mailbox share its folders. A writer can CREATE, RENAME and DELETE other folders (rows of `folders`). A special folder cannot be renamed or deleted (`NO [CANNOT]`).
- `Drafts` shows each draft of the mailbox to each member. Its members share one UID map, as for each real folder (section 18.4).
- Two virtual folders are listed for each mailbox: `All Mail` (`\All`) and `Starred` (`\Flagged`). They are not rows of `folders` (section 18.3.1) (ruling 24).
- `folders` has no `subscribed` field. LIST and LSUB give each folder as subscribed. `SUBSCRIBE` and `UNSUBSCRIBE` change nothing.
- A `reader` member's SELECT acts as EXAMINE: the folder is read-only, a FETCH of a body does not set `\Seen`, and each write (STORE, APPEND, COPY into the mailbox, MOVE, EXPUNGE, CREATE) gets `NO [NOPERM]`. A guest sees no folder of a mailbox.

### 18.3.1 The virtual folders

A message is in one real folder of its mailbox. A virtual folder shows the same messages a second time, so it must not give two UIDs or two flag states to one message in one folder.

- **Members.** `All Mail` holds each shared state row of the mailbox whose folder is not `junk` or `trash`. `Starred` holds each shared state row of the mailbox with `flagged = true`, also not in `junk` or `trash`. Neither holds a draft.
- **Their own UID spaces.** Each virtual folder has its own row in `_mailproto_imap_folders` (the map key `all:<mailbox>` or `starred:<mailbox>`) and its own UIDs in `_mailproto_imap_uids`. Each UID maps to the **same state row** as the UID of the message in its real folder. So a flag is one value: a STORE in any folder, by any writer, writes the one state row, and the other folders and the other members see the change with its MODSEQ (the `_seq` of that row).
- **The sync step.** The real folders use departures of the scope column `folder` (section 18.4). The virtual folders use the changes of the state rows of the mailbox: a row that now matches gets a UID when it has none; a row that no longer matches (moved to `trash`, unflagged, deleted) goes to `_mailproto_imap_vanished` of the virtual folder. The step reads `changed(states, mailbox, <mailbox>, synced_seq)` of the second watched scope column `mailbox`, and the departures of that scope for deleted rows. It drops the draft rows (`thread` null).
- **APPEND** to `All Mail` stores the message in `archive`. APPEND to `Starred` stores it in `archive` with `flagged = true`. The answer has the `APPENDUID` of the virtual folder.
- **COPY** from or to a virtual folder: a COPY to `Starred` sets `flagged` on the state row (no new message; `COPYUID` gives the UID in `Starred`). A COPY to `All Mail` changes nothing and gives the existing UID. A COPY from a virtual folder to a real folder makes a new copy, as for a real folder.
- **MOVE** to `Starred` sets `flagged`; MOVE to `All Mail` puts a `junk` or `trash` message in `archive`. MOVE out of `Starred` to a real folder moves the message and clears `flagged`. MOVE out of `All Mail` to a real folder moves the message (it stays in `All Mail` unless the target is `junk` or `trash`, so the client gets the same UID back in an untagged FETCH, not an expunge).
- **EXPUNGE** in `Starred` of a message with `\Deleted` clears `flagged` and the `deleted` flag; the message stays in its real folder. EXPUNGE in `All Mail` moves the message to `trash` (Gmail behaviour); a second EXPUNGE in `Trash` deletes the message for each member (section 18.7).
- **Quota.** A virtual folder never counts twice: `GETQUOTAROOT` of a virtual folder is the root of its mailbox.
- **SEARCH**, FETCH, CONDSTORE and QRESYNC work in a virtual folder as in a real one.
- CREATE, RENAME and DELETE of a virtual folder: `NO [CANNOT]`.

### 18.4 UIDs **[hard]**

- Each UID map has its own UID space in `_mailproto_imap_folders` and `_mailproto_imap_uids`. A message that enters a folder gets the next UID of that map; a message that leaves it is expunged there. So UIDs grow in each folder, as RFC 3501, section 2.3.1.1 requires.
- **The map keys [hard].** A real folder, Drafts too: its folder id; the members of the mailbox share the map. A draft is shared by the members, so Drafts has one map for each mailbox, as each real folder. The virtual folders: `all:<mailbox>` and `starred:<mailbox>` (section 18.3.1). Each map row keeps its `mailbox`.
- **The sync step.** The UID map of a folder is brought up to date from the state rows. The watched scope columns of `mailproto/states` are `folder` (the real folders and Drafts) and `mailbox` (`All Mail` and `Starred`): the package watches them with `changes().watch` (dav-1b), so the core keeps a departure for each row that leaves a scope. The step reads `changed(states, folder, F, synced_seq)` and `departed(states, F, synced_seq)`: a changed row with no UID gets the next UID; a changed row with a UID gets the new `modseq`; a departed row's UID goes to `_mailproto_imap_vanished`. Then `synced_seq` is the `newest_seq()` read before the step. The step is one private-table write.
- **A folder that moved.** A writer of two mailboxes can move an empty folder to the other mailbox (the `folders.update` rule allows it). So at each step mail-7 checks that the folder's current `mailbox` equals the `mailbox` of the map. On a difference it makes the map again with a new UIDVALIDITY (carry F1 of the S2 security review). No privilege is gained without the check; only the UIDs are stale.
- The step runs when a session selects the folder, at each `NOOP`, `IDLE` wake-up and command that reads the folder, and for each folder that a `follow()` batch touched while a session has it selected.
- **UIDVALIDITY.** A new folder map gets a UIDVALIDITY from the low 32 bits of `_meta.seq` at its creation (never 0). The map stores the database id (dav-1b). A restore of a backup gives a new database id; the next step then makes the map again with a new UIDVALIDITY, so clients sync again (ruling 25).
- A message's UID never changes while it stays in the folder. A flag change does not change the UID.

### 18.5 CONDSTORE and QRESYNC

- **MODSEQ** of a message in a folder is the `_seq` of its state row at the last change (the commit number of the core). It grows across all folders, which RFC 7162 permits. `HIGHESTMODSEQ` is the largest `modseq` of the map and of `_mailproto_imap_vanished` of the folder (ruling 25).
- `CHANGEDSINCE`, `UNCHANGEDSINCE` (STORE with a conflict check: the state row's `_version` is checked by the write, dav-1b), `SELECT (CONDSTORE)`, `ENABLE CONDSTORE QRESYNC`, `SELECT (QRESYNC (...))` with `VANISHED (EARLIER)`.
- `_mailproto_imap_vanished` keeps expunged UIDs for `qresyncRetention` (default 30 days). A client whose known modseq is older than the oldest kept row gets, as RFC 7162 permits, `VANISHED (EARLIER)` for each UID of its known range that is not in the folder now.

### 18.6 FETCH

- `BODY[]`, `BODY.PEEK[]`, `RFC822`: the raw blob, streamed through `files().open`.
- `BODY[<part>]`, `BODY[<part>.MIME]`, `BODY[HEADER]`, `BODY[HEADER.FIELDS (...)]`, `BODY[TEXT]` and partial ranges `<n.m>`: the byte ranges of the part list (section 10.2). A part beyond the indexed parts: the package parses the raw blob again for that FETCH.
- `BODYSTRUCTURE` and `BODY` are made from the part list and the header ranges.
- `ENVELOPE`, `FLAGS`, `INTERNALDATE` (`received_at`), `RFC822.SIZE` (`size`), `UID`, `MODSEQ`.
- A FETCH of a body without `PEEK` sets `seen` (a write as the user).
- `BINARY` is not offered in v1.

### 18.7 Other commands

- **STORE**: the flags map to `seen`, `flagged`, `answered`, `draft`, `deleted`; other flags and keywords to `keywords` (at most 32; then `NO [LIMIT]`). `PERMANENTFLAGS` has `\*`. A STORE writes the shared state row with `as_user`, so the change is a change for each member; a `reader` gets `NO [NOPERM]`.
- **COPY** and **MOVE** in one mailbox: a COPY makes a new index row with `duplicate(raw)` (a second copy in the same mailbox counts in its quota); a MOVE changes the state row's folder (the message leaves the old folder and gets a new UID in the new one, for each member). Between two mailboxes: a new index row in the target mailbox (quota of the target), and for MOVE the source message is deleted. `COPYUID` is answered (UIDPLUS).
- **APPEND**: a literal up to `maxMessageBytes`. A non-synchronizing literal (`LITERAL+`, RFC 7888) above it gets `BAD`, and the connection closes, because its bytes are already on the way. The raw is parsed and stored with `direction = 'draft'` for `Drafts`, `out` for `Sent`, else `in`. Quota: `NO [OVERQUOTA]`.
- **EXPUNGE** and `UID EXPUNGE`: delete each message with `deleted = true` in the folder, for each member of the mailbox, and free its quota bytes at once; its blob goes at the next file trim (ruling 26). Only a writer expunges. The delete is a user delete: it needs a real actor (the open item in section 34, mail-2).
- **SEARCH** and `UID SEARCH`: header, flag, date, size and UID keys run on the index and the state rows. `TEXT` and `BODY` use the FTS index of section 10.6, so they match words, not substrings (ruling 27). `ESEARCH` is not offered in v1.
- **GETQUOTAROOT**, **GETQUOTA**: the mailbox's root `<mailbox name>` with `STORAGE`.
- **ID**: answers `name` `Ferrobase` and the version.

### 18.8 IDLE

- The package instance keeps a table of sessions by (user, map). The `follow()` stream wakes the sessions of each folder that a batch touched: the session runs the sync step and sends `EXISTS`, `EXPUNGE` (or `VANISHED`), and `FETCH (FLAGS MODSEQ)`.
- **Filter by membership.** The follow events of `MailInstance::changes()` are slim, but they hold the `_version` of each `mailboxes` row, and the `_version` changes at each delivery. So a consumer for one user (an IDLE session) acts only on the events of a mailbox where the user is a member; else a user can learn the delivery times of another mailbox (a carry for mail-7).
- An IDLE lasts at most 29 minutes; then the server sends `* OK still here`. The idle limit outside IDLE is `imapIdle` (default 30 minutes, RFC 3501, section 5.4).

### 18.9 Limits

- At most `imapSessionsPerUser` (default 20) sessions for one user. One more gets `NO [LIMIT]` at sign-in.
- A command line or a literal over its limit: `BAD`, and the connection closes when the input cannot be resynchronized.
- A FETCH of more than `imapFetchBatch` (default 1000) messages is answered in batches; the client sees one answer.

## 19. Sign-in

- IMAP `LOGIN` and `AUTHENTICATE PLAIN`, and submission `AUTH PLAIN` and `AUTH LOGIN`, call `Auth::verify_basic(name, password, BasicProtocol::Mail, peer)` (dav-1a). The password is an app password with the scope `mail`, or the account password when the user has no confirmed second factor and the org does not require MFA.
- **The name.** The sign-in name of `auth.signInWith` (email or username). The package also accepts an address of the user's personal mailbox: it maps the address to the user's sign-in name before the call (as tinycld's `addressOwner`, `mail/README.md:273`). An address that maps to no user is passed as given, so the dummy hash runs and the time is the same.
- **The guards** of dav-1a apply: the throttle of class A, the dummy hash, the refusal of a disabled user, of a user who must change the password and of an invited user, and the credential cache, which a change ends at once.
- **Refusals.** All kinds give the same protocol answer (`NO [AUTHENTICATIONFAILED]`, `535 5.7.8`). The throttle gives `NO [UNAVAILABLE]` or `454 4.7.0`. A full hash queue gives the same temporary answer.
- A Basic user acts with the session kind `server` (dav-1a plan, ruling 15). The package's rules allow this kind for the writes that IMAP and submission make.
- **TLS.** A sign-in needs TLS, or a loopback peer on a `/plain` bind. There is no setting that allows a password in plain text over a network.

## 20. Domains

### 20.1 Adding a domain

- An admin makes a `domains` row (client write, rule: admin). The package then makes the domain's first DKIM key (section 20.3) and sets `status = 'pending'`.
- The admin reads the records to publish from `GET /api/mailproto/domains/<id>/records` (section 20.2).
- A domain is removed by a delete of its row. Its addresses go with it (`onDelete: cascade`), and its DKIM keys and dynamic TLS names are released.

### 20.2 Records and checks

`GET /api/mailproto/domains/<id>/records` gives each record with its name, type, value and check result:

| Record | Value | Needed for |
|---|---|---|
| MX | `<domain> MX 10 <hostname>.` (inbound `smtp`); the provider's MX (inbound `webhook`) | Inbound |
| SPF | `v=spf1 a:<hostname> -all` (direct); the relay's include, from `pkg.mailproto.relay.spfInclude` (relay); Postmark's Return-Path CNAME (postmark) | Outbound |
| DKIM | `<selector>._domainkey.<domain> TXT "v=DKIM1; k=rsa; p=<key>"` for each `published`, `active` and `retiring` key (direct, relay); Postmark's DKIM record (postmark) | Outbound |
| DMARC | `_dmarc.<domain> TXT "v=DMARC1; p=quarantine"` (a recommendation; the check only reads that one exists) | A warning only |
| MTA-STS | `_mta-sts.<domain> TXT "v=STSv1; id=<id>"` and `mta-sts.<domain>` A or CNAME to the server | Optional (section 20.5) |
| Autoconfig | `autoconfig.<domain>` CNAME to `<hostname>` | Optional (section 21) |

- **The checks** run through the `Dns` trait. MX: a record points at `<hostname>` (or the provider's host). SPF: `mail-auth` evaluates the domain's SPF for the server's outbound address (`pkg.mailproto.outboundIps`, else the A and AAAA records of `hostname`) and needs `pass`. DKIM: the TXT record holds the public key of the active key. DMARC: a record exists. Postmark: the provider says that DKIM and Return-Path are verified.
- `status` is `active` when the records that the domain's `inbound` and `outbound` flags need pass, `failing` when an `active` domain later fails a check, else `pending`. The send gate reads `checks.outbound_ok` (section 16.9). Inbound mail is accepted for each domain row, whatever its status, so mail does not bounce while DNS is slow.
- **The check again.** A package task checks each domain every hour, and each `pending` or `failing` domain every 10 minutes for its first day (tinycld checks every hour: `mail/server/domain_verify_ticker.go:13`). `POST /api/mailproto/domains/<id>/check` (admin) checks at once. Checks of one domain never run at one time (a per-domain flag in the package instance).

### 20.3 DKIM keys and rotation

- A key is RSA 2048 bits, made with the `rsa` crate in `spawn_blocking`. The private key is sealed (section 8.4) in `_mailproto_dkim_keys`.
- **The selector** is `fb<yyyymmdd>` of the key's creation date, with a letter added when a domain gets two keys on one day (`fb20261217b`) **[hard]**.
- **States.** `published` (made; its record is shown; not used to sign), `active` (signs), `retiring` (does not sign; its record must stay so that mail in transit still verifies), `retired` (deleted after its record is gone).
- The first key of a domain is `active` at once, because no mail was signed before it; the gate refuses sends until the DNS check sees its record.
- **Rotation.** Every `dkim.rotateDays` (default 180) the package makes a new `published` key. When the DNS check sees the new record, the new key becomes `active` and the old one `retiring` with `retire_at` = now + 7 days. The admin is told (a field in `checks` and the records list) to publish the new record and later to remove the old one. With no new record, the old key stays `active`: a rotation never stops mail (ruling 28).
- `POST /api/mailproto/domains/<id>/dkim/rotate` (admin) starts a rotation at once.

### 20.4 Coverage and identities

Section 11.3 gives the reconciler. An identity row is the user's choice of an address and a display name for sending; a user may add an identity for each address of a mailbox where it is `owner` or `member` (the rule of `identities`). The default identity is `profiles.default_identity`, else the personal mailbox's first address.

### 20.5 MTA-STS publication

- For each domain with `pkg.mailproto.mtaSts.mode` not `none` (default `testing`), the package serves `https://mta-sts.<domain>/.well-known/mta-sts.txt`:
  ```
  version: STSv1
  mode: testing
  mx: <hostname>
  max_age: 604800
  ```
- The route is the top-level path `/.well-known/mta-sts.txt`. It reads the `Host` header, takes the domain after `mta-sts.`, and answers only for a domain of `mailproto/domains` with inbound `smtp`; else 404.
- The certificate for `mta-sts.<domain>` comes from `Tls::request_name` (section 8.3) after the DNS check sees that the name points at the server.
- The policy `id` is the hash of the policy text (the first 20 hex characters), so the TXT record changes only when the policy changes. The records list shows it.
- `enforce` is the admin's choice when the domain is stable (`pkg.mailproto.mtaSts.mode`).

## 21. Client setup

### 21.1 Autoconfig (Thunderbird)

`GET /mail/config-v1.1.xml` and `GET /.well-known/autoconfig/mail/config-v1.1.xml`, on `autoconfig.<domain>` or the domain itself. The answer gives IMAP `<hostname>:993` SSL and SMTP `<hostname>:465` SSL (and 587 STARTTLS when it is bound), with the user name `%EMAILADDRESS%`. It answers only for a domain of `mailproto/domains`, and the answer depends on the domain only, so it never says if an address exists (as tinycld, `mail/README.md:82`).

### 21.2 Autodiscover (Outlook)

`POST /autodiscover/autodiscover.xml` and `POST /Autodiscover/Autodiscover.xml` with the POX request. The answer has the IMAP and SMTP settings of the request's domain (the same rule as 21.1). The XML body is at most 16 KiB.

### 21.3 Apple profile

- `POST /api/mailproto/mobileconfig/token` (a signed-in user) gives a token for 10 minutes: the user id and the end time, with a MAC (section 8.4).
- `GET /api/mailproto/mobileconfig?token=<token>` gives a `.mobileconfig` with an email payload: IMAP and SMTP hosts, ports, SSL, the user's sign-in name and the default identity's address. It holds no password. The device asks for an app password at install.
- The profile is not signed in v1 (ruling 33).

### 21.4 Ports to bind

The README tells an operator to bind `mailproto.smtp`, `mailproto.submissions`, `mailproto.submission` and `mailproto.imaps` with the short form of section 8.2, and to give the process `CAP_NET_BIND_SERVICE`.

## 22. Integration

### 22.1 The iTIP handle (for `dav`) **[hard]**

The core module `ferrobase_packages::itip` holds two traits. `mailproto` gives `ItipTransport`; `dav` gives `ItipReceiver` (section 8.4, typed peer handles).

```rust
pub trait ItipTransport: Send + Sync {
    /// Sends one iTIP message (RFC 5546) by iMIP (RFC 6047) from a user of the server.
    fn send(&self, message: ItipOutgoing) -> BoxFuture<'_, Vec<(String, ItipStatus)>>;
}
pub struct ItipOutgoing {
    pub user: UserId,              // the organizer or the replying attendee
    pub from: String,              // the calendar user address (mailto:)
    pub recipients: Vec<String>,   // outside addresses only
    pub method: ItipMethod,        // Request, Reply, Cancel, Counter, DeclineCounter, Refresh, Add, Publish
    pub uid: String,
    pub summary: String,           // for the subject and the text part
    pub ical: String,              // the iCalendar text with METHOD
}
pub enum ItipStatus { Pending, Delivered, Refused { code: String }, NotPermitted }

pub trait ItipReceiver: Send + Sync {
    /// Takes an iTIP message that arrived by mail for a user of the server.
    fn receive(&self, message: ItipIncoming) -> BoxFuture<'_, Result<(), ItipRefusal>>;
}
pub struct ItipIncoming {
    pub user: UserId,              // the recipient
    pub sender: String,            // the From address
    pub sender_verified: bool,     // DMARC pass, or SPF or DKIM pass aligned with the From domain
    pub method: ItipMethod,
    pub ical: String,
    pub message: String,           // the mail message id, for the app's link
}
```

**Outgoing (dav to mail).**

- `dav` names `mailproto` in `peer_versions` as an optional peer. At a scheduling step with outside attendees it calls `PackagePool::handle::<dyn ItipTransport>("mailproto")`. `None` (mail is absent or inactive) keeps the dav spec's rule: `SCHEDULE-STATUS=5.1`.
- `mailproto` checks that `from` is an address that the user may send as (else `NotPermitted`, and dav sets `5.3`). It builds a message: `multipart/mixed` with `multipart/alternative` (a text part with the summary, and `text/calendar; method=<METHOD>; charset=utf-8`), plus an `application/ics` attachment of the same text (for Outlook). The subject is `Invitation: <summary>`, `Updated invitation: …`, `Cancelled: …`, or `<status>: <summary>` for a reply.
- The message goes through the send gate and the queue like each send. No Sent copy is stored: an invitation is not mail that the user wrote (ruling 29).
- The answer for each recipient: queued gives `Pending`, which dav maps to `SCHEDULE-STATUS=1.1`; a gate refusal gives `Refused`, which dav maps to `5.1`. A later bounce updates nothing in dav in v1 (section 32, risk 11).

**Incoming (mail to dav).**

- After the commit of an inbound copy (section 15.3), when the message has a `text/calendar` part with a `METHOD` of `REQUEST`, `REPLY`, `CANCEL`, `ADD`, `COUNTER` or `REFRESH`, and the copy's mailbox is a personal mailbox, `mailproto` calls `receive` of each installed package that gives an `ItipReceiver` (in v1, `dav`) with the mailbox's owner.
- `sender_verified` is true only when DMARC passed, or when SPF or DKIM passed for a domain aligned with the `From` domain. `dav` decides with it: a REPLY updates the organizer's copy only when the sender is verified and is the ATTENDEE that the REPLY names (dav spec, section 18.3, by the same logic as a local REPLY).
- A message with the verdict `junk` or `virus` is not handed off.
- A receiver failure is one `warn` line `mail_itip_receive_failed`; the mail copy stays.

### 22.2 Push for new mail

- After an inbound copy is stored, when its shared state row is in the `inbox` of the mailbox, the package adds (sender name, subject, message id) to the batch buffer of each member user whose `profiles.notify` is `all`. A guest is not a member and gets nothing.
- Every `notifyBatch` (default 2 minutes, as tinycld `mail/README.md:320`) the package drains each buffer: a message that has left the inbox by then (any writer moved it, or deleted it) is dropped for each member. One message gives "New mail from <sender>" with the subject; more give "<n> new messages". It sends through `push()` (section 8.4) with the collapse key `mail` and the data `{ mailbox, message }`.
- A user with no device gets nothing. A push failure is logged.

### 22.3 Live updates

Each change is a row of a collection, so the web app and the native app get it by sync. The package adds nothing for live updates. `thread_states` keeps thread lists cheap (section 15.4).

## 23. Registries **[hard]**

| Registry | Form | Cardinality | Limit | When |
|---|---|---|---|---|
| `mailproto.filters` | Function | Many (one for each package) | 5 s for each call | The end of the filter chain (section 14.1) |
| `mailproto.delivered` | Function | Many | 5 s | After the commit of an inbound copy (section 15.3) |
| `mailproto.beforeSend` | Function | Many | 2 s | In the send gate, before the queue (section 16.9) |
| `mailproto.extract` | Function | Many | 10 s (the most that the core allows), 16 MiB of input | Text extraction of a part type that no built-in extractor reads (section 10.6) |

### 23.1 `mailproto.filters`

Input: `{ envelope: { from, to[], clientAddress, helo, tls }, headers: { <name>: [values] } (at most 64 KiB), auth, verdict, score, reasons, size, parts: [{ type, name, size }], text: <the first 64 KiB of body_text> }`. Result: `{ verdict?: 'accept' | 'junk' | 'reject' | 'discard' | 'tempfail', score?: number, reason?: string (at most 64 characters, [a-z0-9_]), smtpCode?: '5.7.1' }`. An undefined result changes nothing. A throw, a time-out or a bad result: `pkg.mailproto.filterFailure` (`accept`, the default, or `tempfail`), with the `error` line `mail_filter_failed` that names the package.

### 23.2 `mailproto.delivered`

Input: `{ message, mailbox, thread, users: [the members], verdict }`. The function runs as a registry call with full authority, so `ctx.as(user)` is the safe path for a write that a user's rules must check (3c, section 6.5). The state is shared, so a write of a state row changes it for each member of the mailbox, not for one user (section 34). The result is ignored. This is the hook for the app's rules (labels, moves, automations).

### 23.3 `mailproto.beforeSend`

Input: `{ user, identity, from, to[], cc[], bcc[], subject, size, attachments: [{ type, name, size }], path: 'web' | 'submission' | 'itip' | 'registry' }`. Result: `{ refuse?: { reason } }`. A throw or a time-out refuses the send (`mail_send_unavailable`): the gate fails closed.

### 23.4 `mailproto.extract`

Each entry names its types in its registration (`types: ['application/pdf']`). Input: the decoded bytes of the part (at most 16 MiB) and its type. Result: `{ text }` (at most `maxIndexedTextBytes`). The call runs in a job after the commit (section 10.6), never inside a session.

## 24. HTTP routes

| Route | Who | Section |
|---|---|---|
| `POST /api/mailproto/send` | user, scope `write` | 16.10 |
| `POST /api/mailproto/drafts`, `PUT /api/mailproto/drafts/<id>` | user, scope `write` | 16.10 |
| `GET /api/mailproto/messages/<id>/parts/<part>` | user who can read the row | 10.3 |
| `GET /api/mailproto/messages/<id>/html` | user who can read the row | 10.5 |
| `GET /api/mailproto/messages/<id>/raw` | user who can read the row | 10.3 |
| `GET /api/mailproto/domains/<id>/records` | admin | 20.2 |
| `POST /api/mailproto/domains/<id>/check` | admin | 20.2 |
| `POST /api/mailproto/domains/<id>/dkim/rotate` | admin | 20.3 |
| `POST /api/mailproto/reconcile` | admin | 11.3 |
| `POST /api/mailproto/mobileconfig/token` | user | 21.3 |
| `GET /api/mailproto/mobileconfig?token=…` | token | 21.3 |
| `POST /api/mailproto/webhooks/<provider>/inbound`, `/events` | provider credentials | 13 |
| `GET /.well-known/mta-sts.txt` | public | 20.5 |
| `GET /mail/config-v1.1.xml`, `GET /.well-known/autoconfig/mail/config-v1.1.xml` | public | 21.1 |
| `POST /autodiscover/autodiscover.xml`, `POST /Autodiscover/Autodiscover.xml` | public | 21.2 |

When part 2d makes RPCs, the user routes become RPCs with the same bodies.

## 25. Errors and limits

### 25.1 SMTP replies

| Reply | When |
|---|---|
| `250 2.0.0` | Accepted (stored or queued) |
| `421 4.3.2` | The package stops |
| `421 4.4.2` | Idle limit |
| `451 4.3.0` | A database or storage failure; a failed lookup |
| `451 4.7.1` | A filter `tempfail` (ClamAV or rspamd failure with `tempfail`) |
| `452 4.2.2` | A full mailbox at RCPT |
| `452 4.5.3` | Too many recipients |
| `452 4.3.1` | The SMTP spool is full: `spoolBudget` is used up, or the free disk space of the files root is below `spoolFreeMargin` (mail-3, section 34) |
| `454 4.7.0` | The sign-in throttle; a full hash queue |
| `501 5.5.4` | A bad argument |
| `503 5.5.1` | A bad command order |
| `530 5.7.0` | AUTH or STARTTLS needed |
| `535 5.7.8` | A refused sign-in |
| `550 5.1.1` | An unknown recipient |
| `550 5.7.1` | Relay access denied; a DNSBL listing; a DMARC reject; a filter `reject`; a sender or From address not allowed |
| `552 5.2.2` | Over quota at submission |
| `552 5.3.4` | Over `maxMessageBytes`; on port 25, a header section that is too large: over 256 KiB or over 65,536 fields (owner answer Q4 of mail-3, sections 5.2 and 34) |
| `554 5.4.6` | A mail loop |
| `554 5.7.1` | A virus |
| `555 5.5.4` | A MAIL or RCPT parameter that the server does not know or does not offer (RFC 5321 4.1.1.11; mail-3, section 34) |

### 25.2 IMAP responses

`NO [AUTHENTICATIONFAILED]`, `NO [UNAVAILABLE]` (throttle, busy), `NO [OVERQUOTA]`, `NO [NOPERM]` (a `reader` write; a rule refusal), `NO [CANNOT]` (a special folder), `NO [LIMIT]` (sessions, keywords), `NO [NONEXISTENT]`, `NO [ALREADYEXISTS]`, `NO [MODIFIED]` (an `UNCHANGEDSINCE` conflict), `BAD` (syntax, size).

### 25.3 HTTP codes and codes

| Code | Status | Where |
|---|---|---|
| `package_inactive` | 503 | Each route of an inactive package (core) |
| `mail_quota_exceeded` | 507 | Section 10.7 |
| `mail_part_blocked` | 403 | Section 10.3: a part, the raw message or the HTML of a message with the verdict `virus` |
| `mail_no_html` | 404 | Section 10.5: the message has no HTML body |
| `mail_setting_invalid` | a start error (`PackageError`) | Section 27: a list, number or enum key with a bad value. The message is `<key>: <why>` (plan mail-2, ruling 3) |
| `mail_shared_no_owner` | a `warn` line with the mailbox id | Section 11.3: the reconciler finds a shared mailbox with no owner: no `owner` member row of a group or of a user who is not a guest. For example, after the delete of its last owner user (a deleted user counts as a guest), or when each owner row is of a guest (plan mail-2, ruling 10) |
| `mailproto_not_served` | 404 | A top-level path of section 6.1 before mail-8 serves it (plan mail-2, ruling 62) |
| `mail_not_sender` | 403 | Section 16.10 |
| `mail_too_many_recipients` | 422 | Section 16.9 |
| `mail_domain_not_verified` | 403 | Section 16.9 |
| `mail_send_limit` | 429 | Section 16.9 |
| `mail_send_unavailable` | 503 | Section 16.9 |
| `mail_webhook_no_raw` | 422 | Section 13.3 |
| `mail_webhook_refused` | 401 and a `warn` line | Section 13.2 |
| `mail_filter_failed` | an `error` line | Section 23.1 |
| `mail_itip_receive_failed` | a `warn` line | Section 22.1 |
| `mail_mta_sts_testing_fail` | a `warn` line | Section 16.4 |
| `mail_tls_name_missing` | a `warn` line | Section 8.3 |
| `mail_dkim_rotation_waiting` | an `info` line once a day | Section 20.3 |
| `mail_sender_contained` | a `warn` line and a push to admins | Section 16.9 |
| `listener_needs_tls`, `listener_bind`, `listener_unknown`, `listener_port_conflict` | start errors (core) | Section 8.2 |

No log line holds an address, a subject, a body byte, a password or a token. A log line has the kind, the code and an id (a message id or a queue id).

### 25.4 Limits

| Limit | Default | Key |
|---|---|---|
| Message size (inbound, submission, APPEND, web send) | 25 MiB | `maxMessageBytes` |
| Recipients of one transaction or one message | 100 | `maxRecipients`, `sendLimit.recipients` |
| Received headers | 100 | `maxReceivedHeaders` |
| Indexed parts of one message | 256 | `maxIndexedParts` |
| Indexed text of one message (each of two fields) | 1 MiB | `maxIndexedTextBytes` |
| DKIM signatures checked for one message | 10 | constant |
| IMAP sessions of one user | 20 | `imapSessionsPerUser` |
| Keywords of one message | 32 | constant |
| Connections: listen caps | 1,024 open, 32 for one address | `listen.maxConnections`, `listen.maxPerAddress` |
| Connections: throttle class L | 600 in 5 minutes for one address | core constant |
| Handshakes at one time | 256 | core constant |

## 26. Hooks of the app on mail collections

The app can put `guard`, `before` and `after` hooks on the mail collections (packages-4, section 10.3). Writes through `as_user` and `system()` run them (dav-1b). A hook that refuses a delivery write makes that copy fail: the SMTP reply is `451 4.3.0` and the sender retries. An app must not refuse delivery writes in a hook; it uses `mailproto.filters` for that.

## 27. Settings

Each key is `pkg.mailproto.<key>` (env `FERROBASE_PKG_MAILPROTO_<KEY>`). **[hard]**: the key names.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `hostname` | string | required | Section 6.3 |
| `outbound` | `direct`, `relay`, `postmark` | required | Section 16.1 |
| `inbound` | `smtp`, `webhook` | `smtp` | Section 13.1 |
| `maxMessageBytes` | int | `26214400` | Section 25.4 |
| `spoolBudget` | int | `419430400` (at least `maxMessageBytes`) | The most bytes of all SMTP spool files at one time (mail-3, section 34) |
| `spoolFreeMargin` | int | `1073741824` | The free disk bytes of the files root below which DATA and BDAT get `452 4.3.1` (mail-3, section 34) |
| `maxRecipients` | int | `100` | Section 12.1 |
| `maxReceivedHeaders` | int | `100` | Section 12.1 |
| `maxIndexedParts` | int | `256` | Section 10.2 |
| `maxIndexedTextBytes` | int | `1048576` | Section 10.6 |
| `extractInlineBytes` | int | `2097152` | Section 10.6 |
| `defaultQuotaMb` | int | `10240` (0: none) | Section 10.7 |
| `plusSeparator` | string | `"+"` (empty: off) | Section 11.1 |
| `threadSubjectDays` | int | `60` | Section 15.2 |
| `smtpIdle` | duration | `"5m"` | Section 12.1 |
| `imapIdle` | duration | `"30m"` | Section 18.8 |
| `imapSessionsPerUser` | int | `20` | Section 18.9 |
| `imapFetchBatch` | int | `1000` | Section 18.9 |
| `qresyncRetention` | duration | `"30d"` | Section 18.5 |
| `listen.maxConnections` | int | `1024` | Section 8.1 |
| `listen.maxPerAddress` | int | `32` | Section 8.1 |
| `dns.servers` | list | system | Section 12.6 |
| `dnsbl.zones` | list | `[]` | Section 12.3 |
| `dnsbl.action` | `reject`, `score` | `reject` | Section 12.3 |
| `dnsbl.score` | number | `5` | Section 12.3 |
| `dmarcReject` | `reject`, `junk` | `reject` | Section 12.4 |
| `arcTrustedSealers` | list | `[]` | Section 12.4 |
| `junkScore`, `rejectScore` | number | `6`, `15` | Section 14.1 |
| `filterFailure` | `accept`, `tempfail` | `accept` | Section 23.1 |
| `clamav.address`, `clamav.timeout`, `clamav.onError` | string, duration, enum | none, `"30s"`, `tempfail` | Section 14.1 |
| `rspamd.url`, `rspamd.timeout`, `rspamd.onError` | string, duration, enum | none, `"15s"`, `accept` | Section 14.1 |
| `queue.concurrency`, `queue.perDomain` | int | `8`, `2` | Section 16.2 |
| `queue.warnAfter`, `queue.lifetime` | duration | `"4h"`, `"5d"` | Section 16.2 |
| `outboundBind4`, `outboundBind6` | string | none | Section 16.3 |
| `outboundIps` | list | the A and AAAA of `hostname` | Section 20.2 |
| `outboundDane` | bool | `false` | Section 16.4 |
| `relay.host`, `.port`, `.security`, `.username`, `.pool`, `.timeoutSeconds`, `.spfInclude` | as 1e-3 | as 1e-3; `spfInclude` none | Section 16.5 |
| `postmark.messageStream` | string | `"outbound"` | Section 16.6 |
| `postmark.webhookSources` | list | `[]` | Section 13.2 |
| `sendLimit.recipients`, `.userHour`, `.userDay`, `.deploymentDay` | int | `100`, `500`, `2000`, `0` | Section 16.9 |
| `containment.enabled`, `.window`, `.minFailures`, `.share` | bool, duration, int, number | `true`, `"24h"`, `5`, `0.8` | Section 16.9 |
| `dkim.rotateDays` | int | `180` (0: no rotation) | Section 20.3 |
| `mtaSts.mode` | `none`, `testing`, `enforce` | `testing` | Section 20.5 |
| `notifyBatch` | duration | `"2m"` | Section 22.2 |
| `extract.timeout`, `extract.maxInputBytes` | duration, int | `"20s"`, `16777216` | Section 10.6.1 (`extract.processes` and `extract.maxMemoryMb` are removed: the convert service has the limits) |

Secrets: `relay.password`, `postmark.serverToken`, `postmark.webhookSecret`, `rspamd.password`. A setting changes at a restart (1e-1); a secret is read at each use (packages-4, section 26, 4b).

## 28. Testing

### 28.1 Rules

- Red first: each test fails before its code exists.
- No `sleep`, and no time bound except `HANG_GUARD`. A wait is on an event (a watch, a count).
- No random input. Fixtures are files of the crate: messages, DKIM keys, TLS chains of an `rcgen` CA made at the test from fixed seeds, DNS tables.
- No real network: the `Dns` trait has a fake with a fixed table; the outbound connector has a fake that maps an MX host to an in-process SMTP server; Postmark, rspamd and clamd have in-process fakes.
- No fixed port: each test listener binds port 0.
- The clock is the core test clock. Queue backoff, DKIM rotation, tokens and the containment window move with it.
- No `unwrap` or `expect` on a production path. No SQL text from a variable: each value is bound. No `unsafe` in the package or the core changes (`mail-parser`'s own unsafe code is approved as a third-party crate).

### 28.2 Core tests (mail-1a, mail-1b, with `fbtest`)

- The listen layer: caps (`max_open + 1`, `max_per_peer + 1` closed with no byte, with the counts), throttle class L, 256 silent clients hold the handshake places and the 257th waits, a handshake limit of zero cuts a silent client (the twin with one hour stays open), STARTTLS upgrade, a second STARTTLS refused, bytes after STARTTLS and before the handshake dropped (the injection test), the idle limit, the stop with grace.
- `listeners.bind`: each form, `listener_needs_tls` with `tls.mode` off, a TLS form of a JS listener refused, a public address with TLS accepted (the method of 1e-8, ruling 26), port conflicts.
- The mail TLS configuration: no ALPN; a client that offers only `acme-tls/1` gets the normal certificate; no SNI gives the default name; an unknown name aborts; a renewal reaches the next handshake.
- TLS names: a static name joins `tls.domains`; `request_name` orders in `acme` mode against the test ACME server of 1e-8; `files` mode refuses with `NamesFixed`; `_tls_names` survives a restart.
- `seal`/`open` with the AAD, and a master key rotation that seals a `wrapped_tables` value again; `mac`; `users().disable` and the refusal of the last owner; `follow()` from a sequence; typed handles (`None` for an inactive package).

### 28.3 Protocol and pipeline tests (Rust)

A test server with an example app that installs `mailproto` and `dav`, with a seed: two domains, three users, a shared mailbox with a `reader`, a group, a catch-all, and messages of the corpus.

- **Inbound SMTP:** each reply of section 25.1; plus addressing; a catch-all; a group fan-out to two mailboxes stores one blob; a retry after a storage failure stores no duplicate; quota at RCPT and the grace of one message; STARTTLS and the `Received` line; DNSBL `reject` and `score` against the fake DNS.
- **Auth results:** SPF pass, fail and softfail; DKIM pass, a body change that fails, two signatures; DMARC pass, `p=reject` refused, `p=quarantine` to junk; ARC pass with a trusted sealer that overrides; the trace header; a forged Authentication-Results with our id removed.
- **Filters:** built-in heuristics; a fake clamd with EICAR (`reject`; webhook: `virus` and blocked parts); a fake rspamd for each action; a JS filter that refuses, throws, and times out.
- **Extraction:** a fixture of each omnidoc format (ODF included) gives its text through the worker; a PDF that loops is killed at the time limit (a limit of zero; the twin with one hour ends); a bomb is killed at the memory limit; a huge text is cut at the output cap; an HTML attachment with a remote image makes no request; a seccomp kill on Linux for a child that opens a socket (a test-only subcommand).
- **Storage:** a corpus message's part list matches `mail-parser` and each byte range gives the part; `BODY[]` equals the stored bytes; a DKIM signature of a stored message verifies again from FETCH; an S/MIME fixture's signature verifies from FETCH; HTML sanitizer cases; the cache is made one time; FTS finds a word of a text attachment and of a `docx`; a non-member gets 404.
- **Outbound:** the fake MX: MX preference order, a `4xx` on the first host and success on the second, a `5xx` RCPT for one of two recipients, backoff steps on the test clock, a delay warning DSN, an expiry bounce, a null MX; MTA-STS `enforce` with a wrong certificate defers; DANE with fake DNSSEC answers; the relay against the `ferrobase-mail` sink; Postmark against the fake API and its events; a crash between `sending` and the result (the restart takes the row back).
- **DKIM keys:** the first key, a rotation that waits for DNS, `retiring` after 7 days, signing with the active key only, sealed at rest.
- **Send gate and containment:** each check; a fail-closed count; five hard bounces from one user disable the user and push to admins.
- **Submission:** AUTH before TLS refused on 587; an app password with scope `dav` only refused; MAIL FROM and From checks; a `reader`; the Sent copy; the APPEND dedupe.
- **IMAP:** each capability of section 18.1 with its RFC example; UIDs in two folders; a move gives a new UID; CONDSTORE and QRESYNC after a web flag change and a web move (the departure); UIDVALIDITY change after a restore; IDLE wake-up from a web write; FETCH ranges; APPEND over quota; EXPUNGE by one writer deletes the message (its one shared state row) for each member; `reader` writes refused.
- **Sign-in:** the dav-1a guards on IMAP and submission: throttle, dummy hash timing path, MFA user with the account password refused, the address as user name.
- **Webhooks:** a missing or wrong credential (401), a replayed event id, `RawEmail` missing (422), an unknown recipient (403), a partial store (200 with the list).
- **iTIP:** dav sends a REQUEST to an outside attendee (a queued message with `text/calendar; method=REQUEST`, status `1.1`); mail absent (`5.1`); an inbound REPLY with DMARC pass reaches dav and updates the organizer's copy; the same with DMARC fail is handed off with `sender_verified = false` and dav does not apply it.
- **Domains:** the records list for each transport; the checks against the fake DNS; the hourly check on the test clock; MTA-STS policy by `Host`; autoconfig and autodiscover answer only for a known domain; the mobileconfig token's end.

### 28.4 Conformance

- **Message corpus.** A vendored corpus of real messages with odd MIME (as tinycld `mail/server/testdata/corpus/`, `mail/README.md:438`), with a licence check of each source. Each message parses, and each part range is checked.
- **imaptest** (Dovecot's test tool, run as an outside program in CI, not linked) against a test server, where practical. The plan of mail-8 lists the tests that run and the skips; a skip needs the owner's approval.
- **Recorded client flows** of Thunderbird, Apple Mail (macOS, iOS), Outlook (Windows, macOS), the Gmail app and Thunderbird for Android: setup by autoconfig or by hand, first sync, a send, a move, a flag, a delete, IDLE. Recorded one time by hand against a test server, normalized, and replayed in tests (no real client runs in a test), as the dav spec section 23.4.

### 28.5 The manual check

At the end of mail-8, a person runs a server with a real domain and real DNS: sends from Gmail and Outlook.com to it, and from it to them, with each transport. The check reads `spf=pass`, `dkim=pass` and `dmarc=pass` in the receivers' headers, MTA-STS, and each client of section 28.4. The result goes into the plan's ledger.

### 28.6 The seed

`mailproto` has a seed (packages-4, section 15): the users of the example app get profiles and personal mailboxes; a shared mailbox `support` with an `owner`, a `member` and a `reader`; a group `team`; a catch-all; and messages from the corpus delivered through the real pipeline with a fixed clock, so the web app shows threads at once.

## 29. Plan parts

| Part | Contents | Depends on |
|---|---|---|
| core-groups | Core groups: the core collections `user_groups` and `group_members` with rules, the core migration, `follow()` of these two collections (section 8.6) | dav-1a (migration order) |
| mail-1a | Core sockets: the crate `ferrobase-listen` (section 8.1), the TLS forms of `listeners.bind` and `ListenerDecl.tls` (8.2), the mail TLS configuration, static and dynamic TLS names and `_tls_names` (8.3), throttle class L | 4b (merged) |
| mail-1b | Core handles: `seal`/`open` with `wrapped_tables`, `mac`, `push()`, `users()`, `follow()`, `clock()`, typed peer handles and the `itip` traits (8.4) | dav-1a, dav-1b, core-groups (for `follow()` of the core group collections) |
| omnidoc-odf | In the omnidoc repository: ODF text extraction (`odt`, `ods`, `odp`) with `Format` values and MIME entries, merged to omnidoc `main`; the Ferrobase pin moves to that commit | none (omnidoc repository) |
| mail-2 | The crate `ferrobase-pkg-mailproto`: decl, feature, `schema.ts`, migrations, rules, settings; the `Dns` trait and its fake; parse and index (`mail-parser`), raw blobs, part reads, HTML cache (`ammonia`), extraction (the omnidoc extraction worker of section 10.6.1 included), FTS; quota; addresses, use of core groups, coverage, profiles, the reconciler; threads and states; `thread_states`; the seed | mail-1b, core-groups, dav-1a, dav-1b; omnidoc-odf before the extraction task |
| mail-3 | Inbound: the `mail-auth` resolver spike (first task), the port-25 session on `smtp-proto`, auth results, DNSBL, the filter chain (built-in, ClamAV, rspamd, `mailproto.filters`), delivery, `mailproto.delivered`, push batching | mail-1a, mail-2 |
| mail-4 | Outbound: the transport interface, the queue, the `lettre` low-level spike (first task), direct to MX, MTA-STS, DANE, DSNs, DKIM keys and signing and rotation, domain records and checks, the send gate, `mailproto.beforeSend`, containment, the relay (`send_raw` in `ferrobase-mail`), web send and drafts | mail-1b, mail-2 |
| mail-5 | Postmark: outbound API, events, the inbound webhook, webhook credentials and replays, Postmark domain records | mail-3, mail-4 |
| mail-6 | Submission on 465 and 587: AUTH through the Basic handle, the sender checks, the APPEND dedupe link | mail-1a, mail-4 |
| mail-7 | IMAP on `imap-codec` and `imap-next`: sign-in, namespace, folders, UID maps and the sync step, FETCH from ranges, STORE, COPY, MOVE, APPEND, EXPUNGE, SEARCH, CONDSTORE, QRESYNC, IDLE, QUOTA, the virtual folders `All Mail` and `Starred` (18.3.1) | mail-1a, mail-2 |
| mail-8 | Client setup (autoconfig, Autodiscover, mobileconfig), MTA-STS publication, the iTIP handle both ways (with the change of the dav spec's section 18.4 in `dav`), the corpus, imaptest, the recorded client flows, the manual check | mail-3 to mail-7, dav-5 |

- core-groups and mail-1a can run in parallel with each other and with dav-1b. mail-1b follows core-groups. mail-3, mail-4 and mail-7 can run in parallel after mail-2 (mail-3 and mail-7 also need mail-1a).
- Each part ships alone and leaves a server that builds and passes its tests. Until mail-4 the package can be configured with `outbound` set, but a send answers `mail_send_unavailable`.
- Each new crate is vendored in its part, with its licence and its dependencies' licences checked by `cargo deny` (section 33).

## 30. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`. **[hard]** marks a ruling that is hard to reverse.

1. Ruling: the required settings are `hostname` and `outbound`; each other key has a default — without a host name the server cannot greet, sign or get a certificate, and without a transport choice it would send mail in a way that the operator did not choose — an operator who only wants IMAP of imported mail must still choose a transport.
2. Ruling: the four listener names `smtp`, `submission`, `submissions`, `imaps`, with their TLS modes in the declaration **[hard]** — the operator writes them in `listeners.bind`; the IANA service names say what each is — a rename breaks each deployment's configuration.
3. Ruling: the trace headers that the package adds are the same for each recipient of one transaction, and the per-copy address is the index field `delivered_to`, not a `Delivered-To` header **[hard]** — one blob for each received message is the owner's storage rule — a client that reads `Delivered-To` to pick an identity does not find it.
4. Ruling: an Authentication-Results header with our `authserv-id` is removed before the store — RFC 8601, section 5 requires it, and a forged header would mislead clients that read it — the only change of received bytes; a DKIM signature that covered such a header (very rare) fails a later verification.
5. Ruling: a message that does not parse is stored with what could be read, never dropped — mail loss is worse than a poor index — a hostile message can make an index row with few fields. **Changed** by owner answer Q4 of mail-3 (section 34): a header section above 256 KiB is refused on port 25 with `552 5.3.4 Header section too large`; the webhook path stores it as `junk` with the reason `header_too_large`.
6. Ruling: `used_bytes` is kept by the package in the transaction of each insert and delete of a message — a sum query at each delivery is too slow for a large mailbox — a bug can make the count drift; a repair job (`POST /api/mailproto/reconcile`) computes it again.
7. Ruling: a copy counts against each mailbox that holds it, although the blob is stored one time — a quota is a promise to the mailbox and must not change when another mailbox deletes its copy — the disk use can be lower than the sum of quotas.
8. Ruling (changed by the owner decision of 2026-12-22): the state is one row for each message, shared by the members of its mailbox (folder, flags, labels, Sent, snooze and mute); a draft and its row are shared too (owner decision of 2026-12-22, drafts are shared, section 34); `thread_states` is one summary for each thread, derived by the package; the IMAP UID maps are for each mailbox **[hard]** — IMAP flags and folders are for each message; a thread row cannot say which messages are read; one row for each message keeps the cost of a delivery independent of the member count and needs no backfill — members do not keep their own read marks: a read, a move or a delete by one writer is a change for all; this is a parity change from tinycld, which keeps thread state for each user (section 4); the summary lags a web write by one batch.
9. Ruling: a third member role `reader` — tinycld has `owner` and `member` only (`mail/README.md:180`), and the owner asked for roles; a read-only shared mailbox is common — one more value in a public enum.
10. Ruling: groups are the core collections `groups` and `group_members` of the part `core-groups` (owner answer 4); the mail membership rule reads `group_members` directly, with no derived member rows **[hard]** — groups serve each package, not only mail, and derived rows can drift — a rule with a subquery costs more than a direct row; a change of the core group format touches each package that uses it.
11. Ruling (changed by lane mail-gaps, G203): profiles and rule addresses are made by a reconciler (start, hourly, on a change of mail rows or of the core `users`, `groups` and `group_members` through `follow()`, at the first mail sign-in), not by a hook on `users` — a Rust package has no write hook on core collections, and `follow()` covers `users`, so a new user gets its profile and addresses at once — each `users` write wakes the reconciler once (runs during a run merge into one); a change of group membership applies at once.
12. Ruling: delivery and derived writes use `system()`; user actions use `as_user` — the package's routing logic decides who gets a message; the rules decide what a user may change (dav spec, owner decision 5) — a bug in routing can deliver to a wrong mailbox; tests cover each routing case.
13. Ruling: dynamic TLS names for `mta-sts.<domain>` and `autoconfig.<domain>` are a core feature with its own table; in `files` mode they are refused with a warning — MTA-STS needs a certificate for each domain, and the domains change at run time — a core change to the resolver; a `files`-mode operator must cover the names in its own certificate.
14. Ruling: Postmark webhooks are authenticated by HTTP Basic credentials that the package sets through the Postmark API, checked constant-time, with an optional source address allow list; providers that sign are checked by signature **[hard]** — Postmark signs no webhook; owner answer 1 accepts this as a known limit against the "signed" rule of decision 4 — a stolen secret lets an attacker post mail into mailboxes until the secret is changed.
15. Ruling: on the webhook path SPF uses the client address and HELO of the provider's newest `Received` header — the provider is the hop that saw the sender — a provider that changes its header form gives `spf=none` until the parser follows.
16. Ruling: the subject fallback of threading has a 60-day window — tinycld's fallback has no window and joins a `Re:` to an old thread (`mail/README.md:242`) — a reply to a thread older than 60 days with no `In-Reply-To` starts a new thread.
17. Ruling: attachment text comes from omnidoc (ODF included, added to omnidoc itself) in a separate worker process: the convert worker of `ferrobase-convert`, in its background pool (section 10.6.1; owner answer Q3 of 2026-12-21), with its limits, a seccomp filter on Linux, a wall-clock limit and an output cap; `mailproto.extract` can add or replace an extractor — owner answer 3: PDF and office attachments are searchable with no app code, omnidoc is the owner's MIT toolkit with no native code, and a parser of hostile input must not run in the server process — omnidoc is a git dependency pinned to an untagged `main` commit until 2.0 is released, so an upgrade is a manual `rev` change; one process start for each worker part; no seccomp on macOS (development only).
18. Ruling: the queue rows and the Sent copy commit in one transaction before the `250` reply — a message that the client was told is sent must survive a crash — a crash after the remote `250` and before the result write sends a message two times.
19. Ruling: the relay uses its own keys `pkg.mailproto.relay.*`, not the core `mail.smtp.*` — users' mail and the server's own mail often go through different accounts and limits — an operator who wants one relay sets two sets of keys.
20. Ruling: Postmark sends Postmark's own build of the message; the stored Sent copy is our bytes — Postmark's `/email` API takes fields, not raw MIME — the recipient's bytes differ from the Sent copy (headers, boundaries); our DKIM keys are not used for this transport.
21. Ruling: DSNs go only to local mailboxes, and the package never bounces a message that it accepted — each queued sender is a local user, and an accepted inbound message is always stored — none known.
22. Ruling: submission refuses a `From` address that the user may not send as, and does not rewrite it — a rewrite changes bytes that S/MIME or PGP clients signed and hides the client's error — a client with a wrong From setting gets a refusal where tinycld would have fixed it.
23. Ruling: an APPEND to `Sent` with the `Message-ID` of a Sent copy of the last 10 minutes is a duplicate and stores nothing — the server stores the Sent copy, and most clients append their own — a client that appends a changed copy with the same id within 10 minutes keeps the server's copy.
24. Ruling: IMAP has the virtual folders `All Mail` and `Starred`, one of each for each mailbox, each with its own UID space mapped to the same shared state rows, so a message has one flag state in all folders and for all members; they hold no drafts — owner answer 2 (tinycld parity) — clients show each message two times (in its folder and in `All Mail`), and a client that counts folder sizes counts them two times.
25. Ruling: one UID space for each map key (a folder of a mailbox, Drafts too; `All Mail` and `Starred` of a mailbox, section 18.4); UIDVALIDITY from `_meta.seq` at map creation and a new one after a restore; MODSEQ is the core commit number **[hard]** — RFC 3501 needs growing UIDs in each folder; the core sequence is already monotonic and is the change marker of sync — clients store these values; a change of the scheme forces a full resync of each client one time.
26. Ruling (reversed by the owner decision of 2026-12-22): an EXPUNGE or a delete by one writer deletes the message for each member of the mailbox, and its quota bytes are free at once — the state is shared, so there is no state row of one member to remove — a member can delete mail that the other members still want; a `reader` cannot expunge or delete.
27. Ruling: IMAP `TEXT` and `BODY` search use the FTS word index — a substring scan of raw blobs is too slow — a search for part of a word finds nothing (as Dovecot with FTS).
28. Ruling: a DKIM rotation waits for the new DNS record before it switches keys, and the old key stays 7 days as `retiring` — a switch before the record exists fails each signature — a domain whose admin never adds the new record keeps the old key for good; an `info` line repeats each day.
29. Ruling: an iTIP message stores no Sent copy — it is not mail that the user wrote, and dav keeps the event — a user cannot see in mail which invitations went out.
30. Ruling: the iTIP traits are core traits in `ferrobase_packages::itip`, given and taken as typed peer handles — a Rust package cannot call another's code through a JS registry, and a trait in core names no package — a new core module; a third iTIP provider would need the same traits.
31. Ruling: a send counts recipients, not messages, in the send limits — reputation and abuse grow with recipients — a user who writes to a list of 100 uses a fifth of the hourly limit at once.
32. Ruling: the HTML sanitizer is `ammonia` — it is permissive (MIT or Apache-2.0), on `html5ever`, and has an allow-list model as `bluemonday` — a new crate; its policy must be checked against tinycld's corporate-template cases.
33. Ruling: the Apple profile is unsigned in v1 — a CMS signature needs a new crate and the TLS key — iOS shows "Not Verified" at install.
34. Ruling: the throttle class L counts each accepted connection by address for all mail listeners, also port 25 — one rule for all listeners (3c) — a busy sending server (a large provider) that opens more than 600 connections in 5 minutes from one address is refused for a while and retries; the operator can raise `listen.maxPerAddress` but not class L.
35. Ruling: a listener's STARTTLS checks that no byte follows the command before the handshake — CVE-2011-0411 — none.
36. Ruling: the DNSBL list is empty by default — public resolvers are often refused by DNSBL operators, and some zones need an agreement — a new server has no DNSBL until the operator sets one.
37. **Reversed** by the controller ruling of 2026-12-18 (plan mail-3, rulings 23 and 24; section 34): the push batch is durable. Each entry has a `_mailproto_after_commit` row of kind `push`, written in the transaction of the copy, and a start loads the rows into the batch again. The cost is one insert and one delete for each entry; a crash between a push and the delete of its rows sends that push again. The earlier text, for the record: Ruling: the push batch buffers are in memory — a restart loses at most one batch of notifications, and a durable buffer costs a write for each message and member — some new mail after a restart gives no push.

## 31. For the owner

The owner answered each item on 2026-12-17 (section 5.1): the Postmark header credential is accepted as a known limit (ruling 14); IMAP gets the virtual folders (ruling 24); attachment text is built in with omnidoc in a sandboxed worker process (ruling 17); groups are a core part (rulings 10, 11); the other hard formats (schema, state rows, UID scheme, raw blob form, listener names, settings, registries, routes, DKIM selectors) are accepted as written. No item is open.

## 32. Open risks

1. **`mail-auth` and our DNS trait.** `mail-auth` does its own lookups with `hickory-resolver`. If it has no seam for a custom resolver, the tests cannot use fake DNS without a vendored change. mail-3 starts with a spike; a vendored seam is the fallback.
2. **`imap-codec` coverage.** QRESYNC, CONDSTORE and LITERAL+ in `imap-codec` and the server side of `imap-next` must be complete. The plan of mail-7 starts by listing what each crate supports; a missing piece is vendored and added.
3. **`lettre` low-level API.** Per-recipient RCPT results need `AsyncSmtpConnection`. If its API cannot give each reply, mail-4 vendors `lettre` with a small change, or writes the client side with `smtp-proto`.
4. **Postmark message fidelity.** Postmark builds its own MIME. Header pass-through of `Message-ID`, `In-Reply-To` and `References` must be checked against Postmark's documents and a test account in the manual check; threading at the recipient depends on it.
5. **Deliverability.** A new server's address has no reputation. Large receivers can defer or junk its mail even with SPF, DKIM and DMARC. The relay and Postmark transports exist for this. The README says so.
6. **Restarts close mail connections.** There is no socket hand-off. SMTP senders retry; IMAP clients reconnect. An operator who restarts often sees more reconnects.
7. **Two sends after a crash.** A crash after a remote server took the message and before the result commit sends it again at the next start (ruling 18).
8. **Storage growth.** The FTS fields hold up to 2 MiB of text for each message, beside the raw blob. A large mailbox doubles its database size in the worst case. The limits are settings.
9. **State rows in large shared mailboxes.** Closed by the owner decision of 2026-12-22. The state is shared: there is one state row for each message, not one for each message and member, so 100 members × 100,000 messages is 100,000 state rows. A delivery writes one state row and one thread summary, so its cost does not grow with the member count, and a new member needs no backfill. The measurement of the first design (members × messages rows) was stopped before its run and removed (section 34).
10. **Port 25 from cloud hosts.** Many cloud providers block outbound port 25. The `direct` transport then defers everything. The domain check cannot see this; a test connection at start (to the MX of a domain the operator names, `pkg.mailproto.selfTest`) is a later addition.
11. **iTIP bounces.** A bounce of an invitation does not change the attendee's `SCHEDULE-STATUS` in dav in v1.
12. **Throttle class L and busy senders.** See ruling 34.
13. **Client quirks.** Outlook's Autodiscover forms, Apple's IDLE habits, Thunderbird's CONDSTORE use. The recorded flows catch the known ones.

## 33. Crates

| Crate | Version | Part | Note |
|---|---|---|---|
| `smtp-proto` | 0.2 or later, the newest at plan time | mail-3, mail-6 | Apache-2.0 or MIT. 0.1.x was AGPL and is refused. Vendored |
| `imap-codec` | the newest at plan time | mail-7 | MIT or Apache-2.0. Vendored |
| `imap-next` | the newest at plan time | mail-7 | MIT or Apache-2.0. Vendored |
| `mail-parser` | the newest at plan time | mail-2 | Apache-2.0 or MIT. Has unsafe SIMD code; approved (owner decision 9). Vendored |
| `mail-auth` | the newest at plan time | mail-3, mail-4 | Apache-2.0 or MIT. SPF, DKIM, DMARC, ARC, DKIM signing. Vendored |
| `hickory-resolver` | the newest at plan time | mail-2 | MIT or Apache-2.0. DNSSEC feature for DANE |
| `lettre` | 0.11.26 | mail-4 | In the workspace (`Cargo.toml`, pinned `=0.11.26`) |
| `ammonia` | the newest at plan time | mail-2 | MIT or Apache-2.0. HTML sanitizer (ruling 32) |
| `rsa` | 0.10 | mail-4 | In the lock. DKIM key generation |
| `quick-xml` | as dav-2 | mail-8 | Autodiscover XML |
| `reqwest` | in the workspace | mail-4, mail-5 | MTA-STS policy fetch, Postmark, rspamd |
| `omnidoc` | git, `rev` of an omnidoc `main` commit (`95d29724…`, with the ODF merge; Rust 2.0, not yet tagged), moved forward whenever Ferrobase needs a newer omnidoc; the `v2.0` tag or a crates.io version at release | in the workspace (through `ferrobase-convert`) | MIT. The owner's toolkit; attachment text in the convert worker only (section 10.6.1). Crate versions are `0.0.0`, so the pin is the commit id. `mailproto` does not name it |
| `seccompiler` | `=0.5.0`, in the workspace | mail-2 (Task 11a, in `ferrobase-convert`) | Apache-2.0. The seccomp filter of the convert worker (Linux): mail-2 makes its deny list longer |

`rustix` is not used by `mailproto`: the package starts no child, so it sets no rlimit (section 10.6.1).

No crate with an AGPL, GPL or LGPL licence; `viaspf` (GPL) is refused. No Stalwart server crate. A plan that adds a crate checks its licence and its dependencies' licences with `cargo deny`.

### Crates that change

| Crate | Parts |
|---|---|
| A new crate `ferrobase-listen` | mail-1a |
| `ferrobase` (core schema) | core-groups: the core collections `user_groups` and `group_members`, their migration |
| `ferrobase-tls` | mail-1a: `mail_server_config`, the dynamic resolver, `request_name`, `release_name` |
| `ferrobase-packages` | mail-1a: `ListenerDecl.tls`, `RustPackage::tls_names`; mail-1b: `seal`, `mac`, `push`, `users`, `follow`, `clock`, `handles`, `wrapped_tables`, the `itip` module |
| `ferrobase-auth` | mail-1a: throttle class L; mail-1b: `users().disable` with the package actor |
| `ferrobase` | mail-1a: `listeners.bind` forms, the mail TLS names at start, `_tls_names`; mail-2: `pkg-mailproto` in `default` and in `rust_packages.rs`, the key `convert.backgroundWorkers`, one background gate for each backend (org). No hidden subcommand |
| `ferrobase-convert` | mail-2: the background pool, `text_background`, `background_freed`, the longer seccomp deny list (section 10.6.1) |
| `ferrobase-data`, `ferrobase-packages` | mail-2: the join step of `exists` and 8 `exists` in a rule, `verify_bearer`, `SeedContext::files`; the aggregate groups text with `COLLATE BINARY` |
| `ferrobase-mail` | mail-4: `SmtpSender::send_raw` |
| A new crate `ferrobase-pkg-mailproto` | mail-2 to mail-8 |
| `ferrobase-pkg-dav` | mail-8: the optional peer `mailproto` and the `ItipReceiver` |
| `example` | mail-2: the app names `mailproto`; mail-8: the recorded flows' server |

## 34. What is built

This section lists what each part builds. Each part adds a "Built in" line and the decisions that its plan made, as packages-4, section 26 does. Where a decision differs from the text above, this section decides.

- core-groups: built in branch `core-groups` (merge commit `0be3ce4e`, PR #54). Decisions:
  - Names (differ from sections 8.6 and 9): the collection is `user_groups` and the relation field is `group_id`, because `GROUP` and `GROUPS` are SQLite keywords and the name gate refuses them. The gate stays closed. The migration is `0005_groups.sql`. core-groups merged first, so the rebase of dav-1a renumbered its migration to `0006_app_passwords.sql`.
  - Reserved package names: `group`, `groups` and `user` (a package `group` or `user` would own the tables `group_members` and `user_groups`).
  - Ruling 2: the write rules are `inList(user.role, [MANAGER_ROLES_MARKER])`. The server puts the roles of `auth.managerRoles` in the list. The default of that setting is empty, so no user writes groups through sync until the app sets it. TinyCld sets `owner` and `admin`.
  - Read rule (ruling 3): `ne(user.role, 'guest')`. A guest gets an empty snapshot. A guest's insert is `rule_denied`; a guest's update or delete is `not_found`, because the row is not readable.
  - Ruling 4: the name length (1 to 100 characters) is the pair of auth triggers `user_groups_name_check_insert` and `user_groups_name_check_update` with the message `group_name_length`, because the schema has no length option. `install` makes them only when the table `user_groups` exists (a start-time base-set change can run `install` before the core migration).
  - Ruling 5: `sqlite_error` maps a trigger refusal whose message is in `CHECK_TRIGGER_MESSAGES` (`group_name_length`) to `WriteError::InvalidRow`, code `invalid_row`.
  - Ruling 6: the name is unique with the binary comparison of SQLite (case-sensitive). `Team` and `team` are two groups. A unique refusal is `WriteError::Taken`, code `conflict`.
  - Ruling 9: `Database::commit_wake()` is a `tokio::sync::watch` of the `_meta.seq` of the newest commit. It is sent after `on_commit`. A rolled-back write does not move it. The value is seeded at open with the stored seq, so a reopened database does not start at 0. mail-1b builds `follow()` on it.
  - Ruling 11: the `fbtest` collection `shared` (`group_id`: relation `user_groups`, `onDelete: cascade`; `title`) has the read rule `exists(ferrobaseTables.group_members, (m) => and(eq(m.group_id, row.group_id), eq(m.user, user.id)))` and no write rule. Its migration is `0003_shared.sql`.
  - No control op and no CLI command for groups (ruling 12).
  - Constraints for mail-2: (a) each mail relation to `user_groups` (`group_id`) has an index, because a delete of a group looks up its referencing rows through the relation; (b) a data step or a seed that writes `user_groups` in the same run as core migration 0005 checks the name length itself, because the name triggers are installed after the migrations.
  - `commit_wake()` ends with the database: when the database closes, the sender drops and `changed()` returns `Err`. A follower treats that as the end of the stream.
- omnidoc-odf: built in the omnidoc repository, omnidoc PR #206, merge commit `f853bdf3f78076d03ad72198c2182ef86d4b52ba` on omnidoc `main`. mail-2 moves the `rev` pin of section 10.6.1 to this commit. Decisions:
  - A skipped part is counted once for each kind in each document (one skip line for each kind, not one for each item).
  - Caps: `MAX_EXPANDED_SPACES` 1 Mi, `MAX_REPEATED_BYTES` 64 MiB, `MAX_CONTEXTS` 16, `MAX_PICTURE_BYTES` 512 MiB.
  - The headers and footers of a text document are read once for each document.
  - A sheet with no name is `Sheet N`.
- mail-1a: built in `71506ffc` (branch `mail-1a`; plan `docs/plans/2026-12-17-mail-1a.md`). Where a decision below differs from section 8, this list decides:
  - `ListenerDecl::tls` is `ListenerTls { None, Implicit, StartTls }`. `None` is a listener with no TLS mode: it takes the `/plain` form only (ruling 2).
  - `Listener::serve` takes `Vec<std::net::TcpListener>` (each address of one listener name) and gives `Result<Listener, ListenError>`. One cap and one set of handshake places cover all the sockets of the name (ruling 3). `Listener::stop(grace)` gives the last `ListenerCounts`; `ListenLimits` has the field `grace` (5 s in `ListenLimits::mail()`).
  - `Conn::read_idle(limit, close)` takes the close text with the limit (ruling 4).
  - `Conn::read_line(max)` is a buffered read of one line, and `Conn` implements `AsyncRead` and `AsyncWrite` over the same buffer. `start_tls` drops the bytes of this buffer and the bytes that the socket has ready, and counts them in `ListenerCounts::dropped_before_tls`. A handler with its own read buffer drops it itself before `start_tls` (ruling 5).
  - `Conn::start_tls(self, reply: &[u8])`: the layer drops the bytes, then writes the reply, then runs the handshake. The handler does not write the reply (ledger decision of Task 5; it removes the race with a ClientHello that follows the reply). A refusal (`NotStartTls`, `AlreadyTls`, `NoTls`) writes nothing. `Conn::can_start_tls()` says if the handler may offer STARTTLS (ruling 6).
  - A handshake place is a `tokio::sync::Semaphore` of `pending_handshakes` permits for each listener. An `Implicit` accept loop takes a place before each accept; `start_tls` takes one after its reply (ruling 7). A value of 0 is raised to 1.
  - `ConnCap::try_admit` and the public `CapRefusal { Open, Peer }` in `ferrobase-tls` tell the reason of a refusal (ledger decision of Task 4).
  - `ConnThrottle` is a trait of `ferrobase-listen`. The binary implements it over class L of the auth throttle. The caps check first, then class L (ruling 9).
  - `default_name` of a listener is the first name that its package gave in `tls_names`, else the first name of `tls.domains` (ruling 12). The place of `mail_server_config` is `ferrobase_tls::mail` (with `MailTls`, `MailResolver` and `TlsInfo`), not `listener`.
  - `RustPackage::tls_names(&self, settings: &BTreeMap<String, Option<serde_json::Value>>) -> Vec<String>` is a default trait method, called for each active package (ruling 13).
  - The binary starts the TLS service before the binds and before the packages start, with `tls.domains` extended by the static names. `TlsSettings` keeps the operator's list. A failure of a later step ends the service (`tls_ended`) (ruling 14).
  - `Tls::request_name(name, package)` checks the name, gives `NamesFixed` in `files` mode, and stores at most `MAX_DYNAMIC_NAMES` (1,000) rows (`TooManyNames`). `release_name(name, package)` is for the owner only (`NotOwned`) and also deletes the stored certificate of the name (ruling 15 and a ledger decision of Task 3).
  - `request_name` returns the watch after the row is stored and the task started. It does not wait for the order. It is cancel-safe: the work runs in its own task (ruling 16).
  - `_tls_names (name TEXT PRIMARY KEY, package TEXT NOT NULL, added_at INTEGER NOT NULL) STRICT` is a private table of auth beside `_tls_certs`. It holds no secret. At start in `acme` mode each row of an active package is served and gets an order task. In `files` mode the rows stay and each gives one `warn` line, `tls_name_not_served` (ruling 17).
  - The start gives the TLS service the active packages (`TlsConfig::packages`). In `acme` mode a row of `_tls_names` of a package that is not active (removed or inactive) stays in the table, but its name is not served and gets no order task; each such row gives one `warn` line, `tls_name_not_served`. A package that is active again gets its names back at the next restart (final review, item 2).
  - `request_name` of a name with a stored row that the start did not serve reads the row (`CertStore::name_row`, static SQL with a bound name): a row of the same package makes the request serve and order the name and record the owner, with no second row; a row of another package gives `NotOwned`, with no INSERT (re-review, N1).
  - The form `<package>.<name>` binds each address of `tls.bind` on the port of the declaration. Its tests check the plan of the binds (the addresses, the port, the mode) and do not bind (ruling 19).
  - With the default `tls.bind`, the form `<package>.<name>` leaves out an IPv6 address that the host cannot bind (`EAFNOSUPPORT`, `EADDRNOTAVAIL`) with one `warn` line `tls_ipv6_unavailable`, as `bind_all` does; when no address binds, the start stops with `listener_bind`. An address that the operator gives (the address form, or a `tls.bind` that is set) is never left out (B6). One function, `ferrobase_tls::listener::skips_unavailable_ipv6`, makes the decision for both (final review, item 1).
  - At the stop of `serve`, the Rust packages stop first and the TLS service ends after them, the reverse of the start order: a package can release a name while it stops (final review, item 3).
  - The refusals of class L of a listener are one `warn` line a minute, `listen_conn_refused` with the reason `throttle` and the count, with no address, as the caps (final review, item 7).
  - No JS package declares a listener. A bind of a name that no Rust package declares is `listener_unknown` (ruling 21).
  - `ferrobase_tls::listener::bind_std` is public. `bind_std` sets `FD_CLOEXEC` on each Unix host (`SOCK_CLOEXEC` on Linux and Android, `fcntl` after `socket()` on the others).
  - `main.rs` and the log-delivery filter hold the log target `rustls` at `error`, because a `warn` line of `rustls` can hold text of the client (Task 5).
  - `dev` and `test-server` bind each listener in plain mode with no `MailTls`, whatever the declaration says (ruling 22).
- mail-1b: built in branch `mail-1b` (merge commit: the controller fills it in after the merge). Decisions:
  - Names (R1): the code uses `user_groups` and `group_id`, as core-groups built them. The core migrations are `0005_groups.sql` and `0006_app_passwords.sql`.
  - PRK (ruling 2): `MasterKey` keeps the HKDF-SHA-256 PRK (32 bytes, `Zeroizing`) and makes each package sub-key at each call with `from_prk`. The key equals the spec derivation. The process holds a value with the power of the master key for its life.
  - Labels (ruling 3): a package label is 1 to 32 characters of `[a-z0-9-]`, first a letter. The HKDF labels are `ferrobase/1/wrap/pkg/<package>/<label>` and `ferrobase/1/mac/pkg/<package>/<label>`. The package name comes from the context.
  - `wrapped_tables` (ruling 4): `WrappedTable { table, label, select, update, reset }`, static texts. `compile_rust` checks them (`manifest_wrapped`). Each statement runs under an authorizer layer for its table only.
  - Rotation and reset (ruling 5): rotation runs the package statements after the core rows, in one transaction. `secrets.reset` runs each `reset`. The start reads the decls before it loads the key (B6). A sealed package value needs the key file.
  - Key check (R8): `MasterKey::check` and `key_fits` also count the package rows.
  - No seal outside a write (R10, R13, R14; changes ruling 6): `PackageSeal::seal` is gone. `PackageSeal::write` gives a `SealIn`, and `SealIn::seal` gives a `Sealed<'_>` that only a statement of that write can bind. The key of the write is checked against the key check of the database. `open` takes `(label, aad, &[u8])`.
  - Trusted code (R15, R22, R33): Rust packages are compiled-in code. The types stop mistakes, not a hostile author. A peer handle needs no check at the taker. The giver refuses work after its own stop.
  - A refused direct command changes no file (R11): the package refusal runs before any key file change. The blocking work of `reset_directly` and of the open of the direct path (`open_direct`, which `auth`, `backup now` and `files migrate-store` use) runs in `spawn_blocking` (R16).
  - `PackageDb::write_after_core` cannot be called by package code (R12).
  - Actor and users (rulings 7 to 9): the actor is `package:<name>`; `Auth::permit` passes it for a disable only. `users().disable` never enables, deletes or changes a role. `admins()` gives the enabled users of `auth.managerRoles`.
  - Last owner (R17, R19 to R21, R23 to R25): the rule is a set of triggers of `users` (role change, disable, delete) that abort with `last_owner` (409), so it holds on every path. It holds only when `auth.firstRole` is set explicitly. It counts accepted owners only: a pending invite can be revoked. At the start, an explicit owner role with no accepted, enabled user gives one `error` event, and the start goes on. A failed read of that check also goes on. No command writes `auth.roles` or `auth.firstRole`.
  - Push (ruling 10, R27): `push()` uses the one push service and the window of `push.sendsPerMinute` of server code. `ferrobase-test serve` reads the start settings as `serve` does: one read for both.
  - Follow (rulings 11 and 12, R29 to R31): a `Follow` covers the collections of the package and the core collections of `FOLLOWED_CORE` (`user_groups`, `group_members` and `users`; `users` added by lane mail-gaps, G203, ruling 11). `next` gives at most 1,000 changes, at commit edges. A batch has one entry for each row, the newest (R29). The collection list is fixed when the `Follow` is made. A change of the set or of a definition gives `CollectionsChanged` (R30). The column check and the `commit_wake` at an install keep a follower from missing rows or waiting forever (R31).
  - Column types (R32): the column check of a follow read also compares the declared type of each column (`pragma_table_info`, with a bound table name) with the type of its field. The limit that stays: a change that keeps the declared type (the values of an enum, the shape of a json field) is not seen, and one batch can come late. `Follow::waits` is in a build with `test-support` only.
  - Cascade deletes (R37): a delete of a user or of a group removes its memberships by the foreign key (`ON DELETE CASCADE`). The change capture of the write sees each removed membership, so the commit writes a tombstone for it, as for a direct delete, and a follow of `group_members` gives the delete. The final wave tested this on each path (a record write of a group or a user, the system write of `auth delete-user`) and found no defect, so no code changed.
  - Names in `_credentials` (R26): a password change or a reset that makes the `_credentials` row of a user who has none is `address_taken` (409) when the row of another user holds the email or the username of the user. A forced provider remove that makes such a row copies no email or username that another row holds, so the remove does not fail; a user with no copied email gets a password only by R45.
  - Settings of the test server (R28, R36): `ferrobase-test serve` reads `http.port` and `http.sourceMaps` as `serve` does. A `--port` flag wins over the layers, and a `--port` flag with `--set http.port` is refused. With no flag and no value, the port is 0 (a free port). It also reads `channels.*` (R36). The shared check of `serve_settings::read` refuses a misspelled key before the start takes the lock of the data directory.
  - The start of the Rust packages (R34): each decided state is kept with its package, so no path between two starts returns with no stop of the packages that started.
  - Typed handles and iTIP (rulings 14 to 16): the table of handles is a field of the start, not a `static`. `PackagePool` holds it. `ferrobase_packages::itip` has types and traits only. `RustRoutes` holds the same table, so the claim code of dav-1c gets the same handles as the contexts: one table for each start (R35).
  - dav-1b: mail-2 relies on the key `(collection, scope_column)` of `_horizons` that dav-1b made.
- mail-2: built in branch `mail-2` (PR #93; plan `docs/plans/2026-12-18-mail-2.md`). Where a decision below differs from the text above, this list decides. The plan's rulings have their full text in the plan.
  - **The name (owner decision 2026-12-21).** The Rust package is `mailproto`, not `mail`, because an app (TinyCld) has its own JS package `mail`, and a name of the binary is reserved for a package directory. This reverses the decision of 2026-12-14 (packages-4, section 23, item 3). One name everywhere: crate `ferrobase-pkg-mailproto`, feature `pkg-mailproto`, collections `mailproto/<name>`, tables `mailproto_<name>`, private tables `_mailproto_<name>`, registries `mailproto.*`, routes `/api/mailproto/…`, settings `pkg.mailproto.<key>` (env `FERROBASE_PKG_MAILPROTO_<KEY>`), listener keys `mailproto.<name>`, the label of sealed secrets, the peer handle name and the test env `FERROBASE_TEST_MAILPROTO_NET`. These names stay: the app-password scope `mail` and `BasicProtocol::Mail`; the listener names; the top-level paths; the core settings `mail.*`; the core crate `ferrobase-mail`; the Rust type names (`Mail`, `MailInstance`, …), the error and log codes `mail_*`, the migration file `0001_mail.sql` and the lane names (plan rulings 60, 61).
  - Setting keys (ruling 2): a package key is 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes. A key below another key is refused, also by the manifest check. A top-level path can hold `A-Z` (ruling 38).
  - Setting types (ruling 3): a list, number or enum key of section 27 is a `string` key of the core. The package parses it at start: a list is comma-separated and trimmed, a number is a finite decimal, an enum is one of its values. A bad value stops the start with `mail_setting_invalid`. An empty `dns.servers` or `outboundIps` means the default.
  - The declaration (ruling 4) is complete: each key of section 27 except `extract.processes` and `extract.maxMemoryMb`, the four secrets, the four listeners, the five top-level paths, the four registries, each private table of 9.3. A listener whose handler a later part builds closes each connection with `421` or `* BYE` "not yet served". The top-level paths answer 404 `mailproto_not_served` until mail-8 (ruling 62). An exact path is an explicit `PackageDecl::exact_paths` entry of the core.
  - Private tables (rulings 5, 40): `_mailproto_cursors` and `_mailproto_after_commit` (section 9.3). Their keys are `NOT NULL`.
  - Jobs (ruling 6): a package job is a task of the instance that finds its work in the rows. The extraction takes the `messages` rows whose `attachment_text` is null.
  - Folders (ruling 7): the folder of a state row is the id of a `folders` row. The six special folders are of a mailbox (shared state, below): the reconciler makes them, and the store makes them the first time that a state row needs one.
  - Membership rule (ruling 8, owner Q1 = A): two `exists` on `mailproto/members`, the second with one join step on the core `group_members`. A join step counts 2 of the 8 `exists` of a rule. `identities` and `deliveries` get the field `mailbox`. A pair of an `exists` or of a join needs one side that cannot be null. The admin test is the manager marker of `auth.managerRoles` (rulings 9, 41).
  - The last owner (ruling 10): no package guard and no `mail_last_owner`. The `update` rule of `members` needs another owner row, and the `delete` rule refuses an `owner` row. A client removes an owner in two steps (a role change, then the delete). The refusal is the core `rule_denied`. A user delete keeps the user's rows (core 1c spec, section 6a), and a deleted owner does not count as an owner (as a guest); the reconciler then writes `mail_shared_no_owner`. Only a seed purge removes the row and cascades. A guest's owner row still counts for the last-owner guard, so a mailbox can have only guest owners. The reconciler then also writes `mail_shared_no_owner`, and a manager must act. A group's owner row counts as an owner.
  - Other rule decisions of the build: a folder that holds state rows cannot change its mailbox; an owner of a shared mailbox who is not a manager cannot write an address with the local part `*`, `postmaster`, `abuse` or the `email_name` of a user; a guest cannot read `domains`, `domain_groups` or `addresses`; a manager may change `inbound`, `outbound` and the name of a `pending` domain (more than "coverage" of 9.1).
  - One copy (ruling 13): `store_copy` writes one mailbox in one `PackageData::batch_also` of `system()`: the index row, the mailbox counters with their `_version`, the state rows, the thread row, the `thread_states` rows and the private statements of the caller (ruling 39). A `Stale` mailbox row reads again and retries at most 32 times.
  - Duplicates (ruling 14): the check compares `message_id` and the raw blob hash of at most 64 candidates, the newest first.
  - The HTML policy (ruling 18): ammonia's default tags plus the table tags, `center`, `font`, `span`, `div` and `img`. A `style` attribute that holds `url`, `image`, `expression`, `@`, `\` or `src` is removed. An `http` or `https` image becomes `data-src`. `cid:` becomes the part route of the same message, else it is removed. `SANITIZER_VERSION` is 1.
  - Attachment text (rulings 21-26, owner Q3): no worker of the package, no subcommand `__mail-extract` and no sandbox code in the package (this replaces the process and sandbox items of 10.6.1). The text comes from the convert worker of `ferrobase-convert` through `cx.convert()`, in a new background pool (`convert.backgroundWorkers`, default 1) with one background job for each org at a time. A busy pool leaves `attachment_text` null, and the job tries again when a place is free. The worker's seccomp deny list gets the signals to other processes, the access to other processes and the rare kernel calls of ruling 22, and the `fcntl` signal owners, `prlimit64`, `setpriority`, `sched_set*` and `ioprio_set` on another process; the worker starts in its own process group. The CPU time and memory are `convert.cpuMs` and `convert.memoryMb` (1,024 MiB). `extract.timeout` is the wall time of the one call. `extract.processes` and `extract.maxMemoryMb` are removed. The `mailproto.extract` registry is called first for each other part; its limit is 10 s, the most that the core allows (not 30 s); its input is `{ type, name, size, bytes }`.
  - The reconciler (ruling 29) also runs after a follow batch of mail or group rows. `postmaster@` and `abuse@` with no row go to the personal mailbox of each manager (ruling 30). A user who becomes a guest keeps the profile and the personal mailbox; only the `rule` addresses go.
  - The seed (ruling 32, Task 14: `5b365c92`, `c09c4ef8`): `SeedContext::files()` is a new core handle, and a seed put can attach a file to a file field (the core skips only the owner check, because a seed is a superuser job). The seed writes the rows with the values of the pipeline functions. Each id is `cx.id(<key>)` and each time comes from the corpus message, so a second seed run writes the same values. The seed cannot write a core row, so it makes no group `team`: when the app's seed made `team` before it, the group is the `member` of `support`, else a user is (ruling 37).
  - The toolchain floor is Rust 1.98, for `mail-parser` 1.0.6 (ruling 36).
  - `verify_bearer` (ruling 48, owner Q2 = A): `PackageAuth::verify_bearer(headers, needed: ScopeNeed)` checks a bearer as a JS route does. `PackageContext::as_caller` carries the user, the impersonation mark and the scopes into a write.
  - Follow (rulings 45, 57; Task 8b: `c89e1fd0`, `879528f1`, `43c24780`, `4d763afe`; changed by S1, S3, S6 below): one follower task reads `follow()` and gives each batch to the tasks `threads` and `reconcile` (the `backfill` task is removed). Each task keeps its cursor in `_mailproto_cursors` and writes it after its rows. These cases start a full pass of the task: `BelowHorizon`, `CollectionsChanged`, a lag of the event queue and a restore (another database id). A deleted state row is not a reason for a full pass (S5-S7 review, item 4). No cursor is written after a pass that failed for a mailbox. The events carry ids, not rows (`EVENTS` = 64). The events that wait in the queue when a full pass starts are taken into that one pass.
  - Core: the `in` of text literals compiles to one kind guard and an SQL `IN` (`885516bf`, `f8883aa5`). A plain index may end with `id` (`885516bf`).
  - Core: an aggregate groups a text kind with `COLLATE BINARY`, so "Foo" and "foo" are two groups, also on a `NOCASE` column (`021e14c9`; owner ruling).
  - Core: a Rust package route that uses an axum `Path` extractor no longer gets the parameters of the core route. The package router gets a request with only the `ConnectInfo`, `OriginalUri`, `TlsTransport` and `OnUpgrade` extensions (`0d08d3dc`, `76d21ba6`).
  - Tests (owner decision 2026-12-18): random test input is allowed, and a test with random input prints its seed. This replaces "No random input" of 28.1.
  - `messages.references` is `reference_ids`, because `references` is an SQLite keyword (ruling 43). `ParsedMessage.references` keeps its name.
  - `members` can hold the same member two times; `mailbox_users` gives each user one time with the highest role (ruling 44). The binding of the HTML `cid` images and the windows of `messages` are in the README (rulings 46, 47).
  - **Shared state (owner decision 2026-12-22; tasks S1-S9 of the plan).** Each mailbox has shared state: one state row for each message. Folder, `seen`, `flagged`, `answered`, `deleted`, `keywords` (labels), Sent, snooze and mute are shared. `thread_states` and the IMAP UID maps are for each mailbox. An expunge or a delete by one writer deletes the message for each member and frees the quota at once (ruling 26 is reversed). The member roles decide who reads and who writes. A group address (one copy in each member's own mailbox) does not change. A draft is shared too (the owner decision "drafts are shared" below changed the first rule, private drafts). There is no compatibility path: the unreleased `0001_mail.sql` is changed in place. This is a parity change from tinycld, which keeps thread state for each user (section 4). These items replace the text above where they differ: sections 3, 4, 9.1, 9.3, 9.4, 10.7, 11.3, 14, 15.2, 15.4, 16.10, 18.3, 18.3.1, 18.4, 18.7, 18.8, 22.2, rulings 8, 24, 25, 26 and risk 9.
    - Removals (S1, `7ca8f703`, `e8a0e665`; review fixes `8309e8cf`): the member backfill (`backfill.rs`, the follower's `backfill` task and its cursor, the full pass on a member change), the state-row measurement of risk 9 (`examples/state_rows.rs`, `tests/state_rows.rs`; it was stopped before its run, with no numbers), the core `Database::count_groups` and `PackageData::count_by` (their only user was the backfill), section 15.5. These stay: the aggregate `GROUP BY … COLLATE BINARY` and its test, the core `in` change, the index that may end with `id`, the follower drain, and the rules for each cursor after a failed pass.
    - Schema, rules and UID tables (S2, `f6b91fab`; rules tests of the review `289b44ec`): the shapes of section 9.1 and the private tables of 9.3. Rules and their `exists` costs are in section 9.1. `writer` also tests `ne(user.role, 'guest')` (stricter than the plan; no cost). Field rules of `states`: `folder` is written only when `thread` is not null (a draft stays in Drafts); `message`, `mailbox`, `thread` and `received_at` are server only (the field `user` is removed by "drafts are shared" below). A guest reads nothing of a mailbox (test SS11, SG1). A member who leaves reads no state (SR-leave). Each `exists` pair has a side that is not null (T-S2a); each rule is at most 8 `exists` (T-S2b).
    - `folders.mailbox` stays writable by a client on create: a field write rule also runs on an insert, so a server-only `mailbox` would refuse each client folder create. The `folders.update` rule stays at cost 8, and a writer of both mailboxes can move an empty folder (carry F1 to mail-7, section 18.4).
    - The store (S3, S4, `c1d0dd09`, `b93b2cf0`): `store_copy` writes one state row and one thread summary; a draft writes no thread and no summary, and its state row has no thread; a delete by one member frees the quota (tests DS1-DS6, TS1, TS2). The thread lookup by `Message-ID` never reads a draft (`04863ac2`). DS5 names the effect of a delete, not the right to delete (`e2d972ff`). The thread task ignores a state delete, because each path that deletes a state row writes its summary in the same transaction (`59c1f20c`).
    - Special folders (S5, `5fcab44d`; fixes `9035a0e6`): the reconciler makes the six special folders of each mailbox. `identities` create and update use `writer`. Tests FS1-FS4 and T-S5. S5 also added a reconciler step that deleted the drafts of an author who was not a writer, with the index `messages(direction, id)`; "drafts are shared" below removed the step and the index, and the reconciler deletes no draft.
    - The follower (S6, `8595c0c6`): the tasks are `Threads` and `Reconcile`. A new `mailboxes` row (`_version` 1 in the follow event) runs the reconciler, so the mailbox gets its folders; an update does not, because the counters change at each delivery. **Known gap:** a new row that changed again before the follow read it shows `_version` above 1; that mailbox gets its folders at its first delivery (the store's `ensure_special`) or at the next hourly run.
    - The seed (S7, `40c06017`): one folder set for each mailbox, one shared state row for each corpus message, one `thread_states` row for each thread, and one demo draft of the owner of `support` (shared by the members of `support`, below).
    - Guest privacy on the reads (S8, `c24e9bc6`): `/parts`, `/raw`, `/html` and search hide each message from a guest, with the 404 of a missing message (tests HS1-HS3); QS1 is DS5. These reads follow the read rule, so each member reads each draft of the mailbox (below).
    - **The message history (owner answer 2026-12-22).** There are no `read_by`, `read_at`, `changed_by` or `changed_at` fields. The history of a message comes from the core record audit log (lane audit-core). So a user's write of a state row stays an ordinary record write with a real actor (`as_user` or `as_caller`), never raw SQL and never `system()`. A follow-up after audit-core registers `mailproto/states`.
    - **Two rules at 8 of 8.** `states.update` and `folders.update` use all 8 `exists` (section 9.1). This is accepted. The planned way out is a derived bool `members.writes`, which makes `writer` cost 3.
    - **Carries to later lanes.** F1 (mail-7): the UID map step checks the folder's current mailbox against the map (section 18.4). F2 (the send route): the send checks writer and not-guest at send time (section 16.10). mail-7: a consumer of `changes()` for one user filters by membership (section 18.8). A decision about a draft reads `direction` or a null `states.thread`, never the `draft` flag.
  - **OPEN ITEM: the actor of a user delete.** `delete_message` has no caller yet. Its first user caller (the mail-7 expunge, the draft replace and the send of the send-route lane) must give the delete a real actor for the audit log, and must check the right first: `writer(mailbox)` only, also for a draft (a draft has no author term), with tests for a reader, a guest, a user with no `members` row and a writer. Today `PackageData` has no write that runs some ops as a user and others as `system()` in one transaction, and the delete, the counters and the summary must stay in one transaction. So no client delete rule is on `messages` (a client delete stays refused). The direction for audit-core: authority and actor are separate; a package write with system authority records a user as its actor, so the delete, the counters and the summary stay in one transaction with a real actor.
    - **The audit-core API (audit-core Task 3, commit 67e82f92, not on main on 2026-12-22).** Rust: `PackageData::system().with_actor(user_id)` keeps system authority and records `actor_kind = user`; also `Database::system_write_as` and `system_write_checked_as`. `Origin` gets `kind: ActorKind` and `actor: Option<String>`. A new error, `DataError::UnknownActor` (wire `unknown_actor`), breaks exhaustive matches: the second of #93 and audit-core to merge fixes them. JS: `db.withActor(userId)`, on the full-authority db only. A follow-up after both merges registers `mailproto/states` with the audit log and gives `delete_message` its actor with `with_actor`.
  - **Owner decision 2026-12-22: drafts are shared (plan 2026-12-22-mail-drafts-shared).** This reverses the mail-2 ruling that kept a draft from the other members until the send. Each member of a mailbox reads each draft of the mailbox; each writer changes, replaces and sends it. These items replace the draft text above where they differ: sections 3, 4, 9.1, 9.3, 9.4, 10.7, 11.3, 15.2, 16.10, 18.3, 18.3.1, 18.4 and rulings 8, 25.
    - The field `user` of `states` is removed (with its column and its index). `messages.sent_by` keeps who wrote a draft. The draft marker of a state row is a null `thread`. `messages.read` and `states.read` are `member(mailbox)` (cost 3). `states.update` is a writer, a folder of the same mailbox, and no move of a row that is not a draft into Drafts (cost 8). The field rule of `folder` keeps a draft in Drafts until it is sent.
    - The reconciler step that deleted drafts is removed, with its index `messages(direction, id)` and the `drafts` count of the reconcile answer. A draft of an author who left the mailbox, became a `reader` or a guest, or was deleted (`sent_by` keeps its id) stays, and so does a draft whose author a seed purged (`sent_by` null) (section 11.3).
    - These stay: F2 (the send checks writer and not-guest at send time; each writer can send each draft of the mailbox), and a draft gets no thread until it is sent.
    - IMAP: Drafts has one UID map for each mailbox; the map key is the Drafts folder id, as for each real folder (section 18.4). Each member sees each draft of the mailbox.
    - The duplicate check compares a draft with the drafts of the same mailbox, of any author (section 15.2).
    - The delete gate of a user delete is `writer(mailbox)` only, also for a draft (the open item above).
    - A send with `draft` and a draft `PUT` check, at send or save time, that the row is a draft and that the draft's mailbox is the identity's mailbox; else 404 and the draft stays (section 16.10). With no author term, this check binds the draft id to the caller; with the identity check (a writer, not a guest, else 403 `mail_not_sender`) it makes the caller a writer of the draft's mailbox.
- mail-3: built in branch `mail-3` (PR #159; plan `docs/plans/2026-12-18-mail-3.md`). The listener `smtp` serves inbound mail on port 25. Where a decision below differs from the text above, this list decides. The plan's rulings have their full text in the plan.
  - **The `mail-auth` resolver spike (B1).** The published `mail-auth` 0.17.3 checks a message with no network. Each check takes `Parameters::with_cache`. Before the checks, the package's `DnsBridge::prepare` fills the TXT, MX, A, AAAA and PTR caches from the package's `Dns`. Each message has three cache sets: SPF and iprev; the DKIM and ARC keys; DMARC. The reason: one cache keeps only the first parsed kind of a name. The resolver of `mail-auth` has no name server and reads no hosts file. So a read that the caches do not hold opens no socket and gives `temperror`. There is no vendored copy and no `Lookup` seam (owner answer Q2: no vendoring). The costs:
    - The walk copies the lookup order of the 0.17.3 code. An upgrade must compare it.
    - The lookups are sequential.
    - A message has at most 100 lookups (`MAX_LOOKUPS`). The From domain's DMARC and its aligned SPF and DKIM come first.
    - A message has one time budget of 30 s (`AUTH_DEADLINE`).
    - The PTR lookups of SPF (`ptr` and `%{p}`) have a budget of 5 s for each message (`PTR_BUDGET`; B-I2 of the final review). After it, a PTR lookup is "no name", never `temperror`. `mail-auth` reads a PTR error as "no match", so a slow PTR zone cannot stop the DMARC action.
    - The PTR budget also covers the A and AAAA lookups of the PTR names. A lookup that the budget cut is not kept as failed. A later term that is not PTR-based looks up the name again, under `AUTH_DEADLINE`.
    - The From domains that `mail-auth` reads stop at `MAX_FROM_DOMAINS` (4).
  - **DMARC `temperror` (security C41, changed in the final fix round).** The sender controls its own DNS, so it can make any SPF or DKIM lookup time out. A DMARC `temperror` of the From domain with `p=reject` or `p=quarantine` gets `451 4.7.1` on port 25. A `temperror` whose policy is not known (the `_dmarc` lookup failed) gets the same reply. On the webhook path the copy goes to `junk`. The reason is `dmarc_temperror`, and one `info` line `mail_dmarc_temperror` names the message id. A trusted ARC pass clears it. A `temperror` with `p=none` or no record has no action.
  - Known limit: the SPF void-lookup limit of RFC 7208 4.6.4 (a SHOULD) is not applied. `mail-auth` 0.17.3 has none, and a walk that stops early makes misses.
  - **Crypto (B2; owner Q2, Q3).** `mail-auth` is `=0.17.3` with `default-features = false` and the features `rust-crypto`, `dns-hickory` and `arc`. `mail-auth` has no `ring` feature since 0.14. Its other provider is `aws-lc-rs` (refused, Q3). 0.17.3 is the first version whose `rust-crypto` uses `rsa` 0.10. So the lock has one `rsa` (0.10.0). `dns-hickory` is needed to compile and uses the workspace `hickory-resolver` 0.26.4 (one version of `hickory-resolver` and of `hickory-proto`). `mail-auth` brings no `aws-lc-rs` and no `openssl`. The DKIM verifier gives `pass` for a 1024-bit and a 2048-bit RSA key and for Ed25519. `smtp-proto` is `=0.2.5`.
  - **Core change (owner answer Q1).** `PackageFiles::temp()` gives a file of mode 0600 in the temp area of the files root. The file is removed on drop, and at the next start after a crash. DATA and BDAT spool to it. This differs from "no core crate changes" for this part.
  - **Core change.** `ferrobase-js` has the additive `Pool::call_registry_withheld` (and the `PackagePool` wrapper). A failed entry writes its log line with the registry name and a fixed code. The line has no throw text and no stack. `mailproto.filters`, `mailproto.delivered` and `mailproto.extract` use it (security C50). The other registry calls are not changed.
  - **The reply `555 5.5.4` (B3, Task 2).** A MAIL or RCPT parameter that the server does not know or offer gets `555 5.5.4` (RFC 5321 4.1.1.11). It does not get `501 5.5.4`. Examples are DSN, `AUTH=`, REQUIRETLS and BINARYMIME. This adds a row to section 25.1. A port-25 `AUTH` gets `502 5.5.1`.
  - Ruling 5: a command line is at most 4096 bytes with its CRLF; a longer line gets `500 5.5.2` and the connection closes. The end mark of DATA is CRLF-strict (`.` LF and LF `.` CRLF do not end the data).
  - Ruling 7: DATA and BDAT spool to `PackageFiles::temp()`. Over `maxMessageBytes`, DATA reads and drops the rest and answers `552 5.3.4`. A BDAT chunk that alone is over `maxMessageBytes` gets `552 5.3.4` and the session closes (the bytes of an unread chunk cannot be skipped). At most 4 messages (`MAX_PARALLEL_DATA`) are in memory at the end of the data. The wait for a place has a bound of 5 minutes (`DATA_PLACE_WAIT`, half of the 10 minutes of the client; M3 of the final review), then `451 4.3.0`.
  - **The spool budget (A-I1 of the final review).** All spool files of the instance hold at most `spoolBudget` bytes at one time (default 400 MiB). A write over the budget ends the message with `452 4.3.1`. When the budget is used up, `DATA` and the first `BDAT` chunk get `452 4.3.1` at once. They also get `452 4.3.1` when the free space of the files root is below `spoolFreeMargin` (default 1 GiB). The free space is read with `statvfs` on a blocking thread. Each remove of a spool file on an async path runs on a blocking thread too (A-I2).
  - **HELO (A-M2 of the final review).** After `HELO`, the session offers no extension. The `Received` field says `SMTP`. `BDAT` gets `503 5.5.1`, and each `MAIL` parameter gets `555 5.5.4`.
  - Ruling 10: the checks at RCPT are, in order:
    - the count (`452 4.5.3`);
    - the DNSBL (`550 5.7.1`). `postmaster@`, `abuse@`, a sub-address of one and the bare `<Postmaster>` are exempt;
    - the routing (`550 5.7.1` relay, `550 5.1.1`, `451 4.3.0`);
    - the quota (`452 4.2.2`). A group is refused only when no member mailbox has room. A failed room read of one member does not refuse the group when another member has room.
  - Ruling 11 and spec ruling 36: the DNSBL list stays empty by default. An answer in `127.255.255.0/24` is a refused query, not a listing (one `warn` line `mail_dnsbl_refused` for each zone in 10 minutes at most). At most 16 zones. The reason code is `dnsbl_` and the zone, lower case, `_` for each byte outside `[a-z0-9_]`, cut to 64 bytes.
  - Ruling 14: the built-in scores are constants of `filters/builtin.rs`:
    - no `Date` 1; no `Message-ID` 1;
    - a `From` of our domain that fails DMARC 5;
    - a display name with an address of another domain 2;
    - an executable attachment name 4;
    - more than 50 `To` and `Cc` addresses 2;
    - a body of one IP link 3.
  - The limits of ruling 14: the IP link must be a dotted IPv4 address or an IPv6 literal. The executable check reads only the file names. Our domains match exactly. Each reason code is made by `ReasonCode::new` (1 to 64 bytes of `[a-z0-9_]`); the step codes use `_` (`clamav_tempfail`, `rspamd_error`, `rspamd_soft_reject`).
  - Ruling 16: the result keeps the action of a step apart from the score. The thresholds apply one time, after the last step, and never lower an action. On port 25 a `reject`, `tempfail` or `virus` action ends the chain. On the webhook path no action ends it. So ClamAV scans the stored copy of a DMARC reject. The registry sees the copy of an rspamd soft reject or greylist. A ClamAV or rspamd failure with `onError = tempfail` ends the chain on both paths.
  - Ruling 17: `tempfail` is `451 4.7.1`; `reject` is `550` with the code of the step (default `5.7.1`); `discard` is `250` with nothing stored. `From` fields of more than one domain are always `550 5.7.1 Multiple From domains` (webhook: `junk`).
  - Ruling 20 (T10-b, T10-c, T10-d, T10-e, M-2): a `mailproto.filters` answer never lowers the action or the score. It sees the verdict before the thresholds, and the auth results after the ARC override. The result check refuses an `smtpCode` whose class differs from the verdict. It also refuses the reserved reason codes: `virus`, `header_too_large`, the DMARC and heuristic codes, and the prefixes `clamav_`, `rspamd_`, `registry_` and `dnsbl_`. The input `headers` is an object of lower-case names, each with its values in message order, unfolded, at most 64 KiB, with no trace block.
  - **Owner answer Q4 (changes spec ruling 5).** Port 25 refuses a header section above 256 KiB with `552 5.3.4 Header section too large`. The webhook path stores it: the verdict goes up to `junk` (a virus stays), with the reserved reason `header_too_large`, and DMARC is `permerror`. The size, empty and loop checks apply on both paths. A header section of more than 65,536 fields is too large too (B-I1 of the final review): `mail-parser` skips the fields after its limit. The `From` domains that `mail-auth` reads are added to the domains of the index, for the DMARC policy and the count of `From` domains.
  - **One transaction for all copies (Task 11, carry 1; changes plan ruling 22).** The copies of one message and their after-commit rows are in ONE `PackageData::batch_also`. A failed read or write gives `451 4.3.0`, and no copy stays. The retry of the sender stores each copy one time. There is no "stored copies stay". The blob of a failed try has no index row, and the files trim removes it. The room of each mailbox is read before the transaction. So parallel deliveries can take a mailbox over its quota (accepted, Task 11 M1). The most is `MAX_PARALLEL_DATA` (4) messages plus the webhook calls in flight, each up to `maxMessageBytes`.
  - **R-MAIL-2 (the dedupe of the inbound path; T11-a, T11-b, M2).** A relay retry has a new trace block, so the blob hash of section 15.2 step 1 does not find it. On the inbound path, a copy is a duplicate only in one case. Its mailbox has an inbound row of the last 7 days with the same `message_id` and `dkim_b`. The key `dkim_b` comes from the first DKIM signature that passes, with these properties:
    - its `d=` is the From domain or a subdomain;
    - it has no `l=`;
    - its `h=` covers `Message-ID` and `From`.
  - The key is the base64 `b=` of that signature, then `:`. Then comes the SHA-256 (lower-case hex) of the header block of the received bytes. With no key, the copy is always stored. A retry whose copies are all duplicates stores no blob (M1 of the final review). Two copies of one signed message that arrive at the same time can both be stored. This is the safe failure (M10).
  - **R-MAIL-1** (a router-fronted shard: no greeting, no STARTTLS) is carried to mail-6. `TlsInfo::started_in_front` was not on `main` when Task 3 started.
  - Ruling 23 and spec ruling 37 (reversed): the push batch is durable. Each entry has a `push` row; the drain deletes the rows after the push call; a start loads the rows again. At most 100 entries of a user keep their text. A refused push is one `warn` line `mail_push_failed`, and its rows are deleted.
  - Ruling 24 (controller ruling of 2026-12-18; section 15.3): after-commit work is durable and runs at least once. The rows are written in the transaction of the copies. The runner retries a busy row after 1, 5, 15 and 30 minutes, then each hour. It drops a row older than 24 h at a retry (`mail_after_commit_dropped`). A `mailproto.delivered` entry must accept a repeat. `AfterCommitHook` (`kind`, `wants`, `run`) is the hand-off point of mail-8 (iTIP); the list of hooks is empty in this part.
  - The push drain (C-I1 and M3 of the final review): the drain reads the push users of each mailbox again. It drops the entry of a user who is no longer a member, is a guest or deleted, or has `profiles.notify` other than `all`. A stop ends a drain that runs; its rows stay for the next start.
  - The stop: the handle stops the listeners before the tasks (Task 13 review m5). So a session in DATA completes while the after-commit runner still runs. The grace of 5 s bounds that wait. A delivery cut after its commit gets no reply, and the client sends it again. An unsigned message can then be stored two times.
  - Tests: the server-level filter tests (G2-G5, ruling T10-a) and push tests (N4-N6, ruling T12-a) moved to Task 13. The reason: the listener `smtp` was a placeholder until then.
  - Later parts: the webhook route of `inbound = webhook` is mail-5 (it calls `receive` with `InboundPath::Webhook`); `mailproto.beforeSend` is mail-4 (the send gate, which mail-6 uses).
- mail-4: not built. The result of the `lettre` low-level spike goes here.
- mail-5: not built.
- mail-6: not built.
- mail-7: not built. The list of `imap-codec` and `imap-next` support goes here.
- mail-8: not built. The list of imaptest tests that run and that are skipped goes here.
