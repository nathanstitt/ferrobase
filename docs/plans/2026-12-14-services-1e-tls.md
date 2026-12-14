# Services Part 1e-8: TLS Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ferrobase serve` gets its own HTTPS listener: with `tls.mode = acme` it gets and renews certificates from an ACME service (TLS-ALPN-01 by default, HTTP-01 on `tls.httpPort`) and keeps them sealed in the database; with `tls.mode = files` it serves a certificate and a key from files that it reads with permission checks and reads again when they change. Each request of the TLS listener carries the `TlsTransport` marker, each answer has `Strict-Transport-Security: max-age=31536000`, the listener speaks HTTP/1.1 only and keeps the limit of the first head after the handshake, and a listener of a later part (3c) gets the current certificate of a name through `Tls::certificate(name)`.

**Architecture:** A new crate `ferrobase-tls` holds the certificate parse, the resolver of `rustls`, the TLS listener (handshake limit, bounded queue, ALPN, head guard after the handshake), the ACME client (`instant-acme` over our own owned `reqwest` client, polling on the clock of the database), the `Tls` service (the managed names, the renewal, the files mode) and, with the feature `test-support`, a test ACME server (RFC 8555 subset, a CA of `rcgen`, a check of each challenge by a real connection). It depends on `ferrobase-data` (the clock) and `ferrobase-sync` (the head guard) only of the workspace, and it stores its state through a trait (`CertStore`) that the binary implements. `ferrobase-auth` gets the two sealed private tables and their functions. `ferrobase-config` exports its checked file read. The binary holds the keys `tls.*`, the listeners of `serve`, the plain HTTP listener of HTTP-01 and the wiring.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `rustls` =0.23.48 and `tokio-rustls` =0.26.6 (`ring`), `rcgen` =0.14.12, `x509-parser` =0.18.1, `rustls-pki-types` =1.16.0, `instant-acme` =0.8.6 (new; `default-features = false`, feature `ring`), `reqwest` =0.13.5, `p256` 0.14 (the JWS check of the test server), `axum` 0.8, `tokio`.

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 11.2 (binding, including lines 429-430 that PR #39 added). An executor also reads sections 3, 5.5 and 5.8 (the keys and the secrets of 1e-1), 7.1, 8.1, 9.1 and 10.1 (the owned clients, the logs and Sentry, the lessons of each sub-part), 12 (rulings 34 and 35), 13 (item 11: the TLS state in the database, approved and binding) and 14. The plain HTTP rule: `docs/plans/2026-12-14-http-trusted-proxy-plain-http.md` (rulings 7 and 11). The 1e-7 plan (`docs/plans/2026-12-14-services-1e-push.md`, on its branch) for the HTTP/1.1 rule of the listeners. Facts: `docs/plans/2026-12-14-services-1e-tls-facts.md` (cited as "fact F<n>" and "fact B<n>"). The model of form: `docs/plans/2026-12-14-services-1e-backups.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 34 and 35 and spec section 13 item 11 apply; these add the details of the plan.

1. Ruling: a new crate `ferrobase-tls` with the modules `error`, `certified` (the parse of a chain and a key, the validity, the renewal time), `resolver`, `listener`, `acme_http` (the owned client), `acme` (one order), `store` (the trait `CertStore`), `service` (the `Tls` service and the files mode) and, with the feature `test-support`, `test_acme`. Of the workspace it depends on `ferrobase-data` and `ferrobase-sync` only. The binary implements `CertStore` over the functions of `ferrobase-auth` — the auth crate stays free of ACME and `rustls`, and the TLS work has fast tests of its own with an in-memory store — one more crate.
2. Ruling: `instant-acme` =0.8.6 with `default-features = false, features = ["ring"]`, NOT `hyper-rustls`. Each request goes through our own `HttpClient` (ruling 3), so the ACME traffic has the rules of every owned client, and `instant-acme` brings no second HTTP and TLS stack. It is fetched one time in Task 1 (fact F3) — the brief's client rules hold for ACME too; spec 14 named `hyper-rustls` — if `instant-acme` needs `hyper-rustls` for a type that the plan uses, Task 1 stops and reports (see "For the owner").
3. Ruling: the owned ACME client (`acme_http::OwnedClient`). A `reqwest::Client` with `.no_proxy()`, `.redirect(Policy::none())`, `.connect_timeout(10 s)`, `.read_timeout(30 s)` (a backstop) and `.http1_only()`; the roots are the system roots, or (feature `test-support` only) the roots of the test. Each request: the URL must be `https` (the directory URL and each URL that the ACME service gives; another scheme is `TlsError::AcmeUrl`), a deadline of 30 s on the clock of the database for the whole exchange, the body read up to 1 MiB (more is `TlsError::AcmeAnswer`). A `reqwest` error, a URL, a body, a nonce, a key and an account credential are never formatted: an error is a fixed word (`acme_timeout`, `acme_connect`, `acme_network`, `acme_status`, `acme_answer`, `acme_url`) — the lessons of 1e-3 to 1e-7 — none.
4. Ruling: the plan never calls `Order::poll_ready` or `Order::poll_certificate`: they wait with `tokio::time::sleep` on the wall clock (fact F4). The crate polls with `Order::refresh` and `Order::certificate` and waits between two tries on the clock of the database: it checks first, then waits 1 s, 2 s, 4 s, … at most 30 s between two tries, and gives up after 10 minutes of the clock for one order (`TlsError::AcmeTimeout`). A test moves a `TestClock`; a test ACME server that answers at once makes the first check succeed with no wait — the test rules (no real time) and the spec ("renewal on the test clock") — an ACME service that is slower than 10 minutes fails the order, and the renewal tries again later (ruling 16).
5. Ruling: part 1e-7 merges first. Task 1 rebases this branch on `main` after that merge (fact B1). If 1e-7 is not merged when Task 1 starts, the controller stops and reports: the HTTP/1.1 rule of the TLS listener (the cut of the HTTP/2 preface after the handshake, fact F21) and the counts of the settings tests (fact F20) depend on it — the expected order; one rebase at the start costs less than one at the end — a wait for the merge of 1e-7.
6. Ruling: the keys (each a deployment key with no flag; env names `FERROBASE_TLS_*`; no secret key): `tls.mode` (`off`, the default; `acme`; `files`); `tls.port` (0 to 65 535, default 443; 0 is a free port, for the tests); `tls.bind` (NEW, repeat: IP addresses; default `0.0.0.0` and `::`); `tls.domains` (repeat: DNS names; default the host of `http.publicUrl`); `tls.acme.directory` (`letsencrypt`, the default, `https://acme-v02.api.letsencrypt.org/directory`; `staging`, `https://acme-staging-v02.api.letsencrypt.org/directory`; or an `https` URL); `tls.acme.email` (optional); `tls.acme.challenge` (`tls-alpn-01`, the default; `http-01`); `tls.httpPort` (0 to 65 535, default 80; used only with `http-01`); `tls.certFile`, `tls.keyFile` (absolute paths; required with `files`, refused with `acme`). A domain is lower-case ASCII (an IDN is given as punycode), 1 to 253 bytes, labels of 1 to 63 bytes of `[a-z0-9-]` not starting or ending with `-`, at least two labels, no IP address, no `*`. `tls.acme.email` is ASCII, at most 254 bytes, one `@`, no space or control character, and is never printed in a message or a log line. A bad value stops the start with the key, its source and the rule, never the value of `tls.acme.email`. With `tls.mode = off` a set `tls.*` key gives one `warn` line `tls_keys_unused` — spec 11.2 and its defaults; `tls.bind` because spec 11.2 names no address and `serve` binds `127.0.0.1` only today (fact F10) — the key names and defaults are public (see "For the owner").
7. Ruling: the TLS listener binds each address of `tls.bind` on `tls.port`. An IPv6 address is bound with `IPV6_V6ONLY` (so `0.0.0.0` and `::` coexist on Linux and macOS; fact B7). When `tls.bind` is the default and the bind of `::` fails with `EAFNOSUPPORT` or `EADDRNOTAVAIL` (a host with no IPv6), the start goes on with one `warn` line `tls_ipv6_unavailable`; each other bind failure stops the start with the address and the key. The loopback listener of `http.port` stays as it is (fact F10): a health check and a proxy on the same host keep it. Both binds happen in `start`, before the ready line — the first listener of `serve` that is not loopback; the plain HTTP rule of PR #39 is what protects it — a port below 1024 needs the right to bind it (the README says `CAP_NET_BIND_SERVICE`).
8. Ruling: with `tls.mode` on, `http.publicUrl` must be `https`, and its host must be one of `tls.domains` (the default of `tls.domains` is that host). An IP host is refused with `acme` (ACME gives no certificate for an IP address here) and accepted with `files`. The port of the public URL is not checked (a NAT can map ports) — cookies of 1c are `__Host-` and need `https`; one name for the origin and the certificate — an operator with a port map sets the public URL by hand.
9. Ruling: the listener (`ferrobase_tls::listener::TlsListener`). TLS 1.2 and 1.3, the provider `ring`, no client certificate, the resolver of ruling 12, ALPN `[http/1.1, acme-tls/1]` (fact B5: a client that offers only `h2` fails the handshake; a client with no ALPN gets HTTP/1.1). At most `PENDING` = 256 connections are in a handshake or wait for the server: a place is taken before the accept (the dev model, fact F5). Each handshake runs in its own task with the limit `HANDSHAKE_LIMIT` = 10 s. After the handshake: a connection whose protocol is `acme-tls/1` is closed at once (it was a validation, RFC 8737 section 3); each other stream is wrapped in `HeadTimeoutIo::new(stream, head_limit)` (fact F6; `head_limit` is `HEAD_TIMEOUT` = 30 s in `serve`), so the first head must be complete within the limit AFTER the handshake, and (with 1e-7) the preface of HTTP/2 cuts the socket (fact F21). Each accepted socket gets `TCP_NODELAY`. The listener is given to axum through `tap_io`, so `ConnectInfo<SocketAddr>` works (fact B6) — spec 11.2 and the 1e-7 rule "HTTP/1.1 only"; the dev listener has the handshake limit only, which this plan does not copy — 256 slow handshakes fill the queue for 10 s (see "Open risks").
10. Ruling: the router of the TLS listener is `app_router(…)` (the same router as the loopback listener) with two layers: a `map_request` that puts `TlsTransport` in the extensions of each request (spec 11.2, line 429), and a layer that adds `Strict-Transport-Security: max-age=31536000` to each answer that has none. With `tls.mode` on, the loopback router and the router of `tls.httpPort` get the HSTS layer too ("answers get" HSTS, spec 11.2; a browser ignores it over plain HTTP, RFC 6797 section 8.1) — one rule for each answer; no `includeSubDomains` and no `preload`, which the spec does not name — an operator who wants `includeSubDomains` sets it at a proxy.
11. Ruling (the reconciliation of spec 11.2 line 423 with line 430): the listener of `tls.httpPort` exists only with `tls.acme.challenge = http-01`, binds the addresses of `tls.bind`, and never serves the app. In this order: (a) `GET` of `/.well-known/acme-challenge/<token>` answers the key authorization of a live HTTP-01 challenge (`200`, `text/plain`), else `404`, for each peer (the validator of the ACME service is not loopback); (b) a request that carries a session — an `Authorization` header, a path `/api/auth` or below it, or the path `/ws` — from a peer that the plain HTTP rule refuses (`PlainHttpPeers::allows(peer, false, has_origin)` is false) gets `403 insecure_transport` with the body of `routes_http::refuse`, never a redirect; (c) each other request gets `308 Permanent Redirect` to `https://<host><port part><path and query>`, where `<host>` is the `Host` of the request when it is one of `tls.domains` (without its port) and else the first entry of `tls.domains`, and `<port part>` is empty for `tls.port = 443` and `:<tls.port>` else. A redirect of a request with a credential would teach the client that plain HTTP works and repeat the credential; a redirect of the rest is the normal port-80 behaviour — spec 11.2 says both; (b) is the narrower rule and wins where they meet — a client of a loopback or trusted peer that sends a bearer to port 80 gets a redirect, not the app.
12. Ruling: the resolver (`ferrobase_tls::resolver::CertResolver`). With `acme`: one certificate for each entry of `tls.domains`, chosen by the server name of the client (compared in lower case); no server name gives the certificate of the first domain; an unknown name aborts the handshake (`None`). A client whose ALPN list is exactly `[acme-tls/1]` gets the validation certificate of its server name when a TLS-ALPN-01 challenge of that name is live, else the handshake aborts; such a client never gets a real certificate and a client with another ALPN list never gets a validation certificate. With `files`: the one certificate of the files for each name of `tls.domains` and for no server name; an unknown name aborts — RFC 8737 and RFC 6066 — a client with no SNI that wants another domain sees the first one.
13. Ruling: the storage (spec section 11.2 and ruling 35). Two private tables of auth, made by `install` (`CREATE TABLE IF NOT EXISTS … STRICT`): `_tls_certs ("name" TEXT PRIMARY KEY NOT NULL, "chain" TEXT NOT NULL, "key" BLOB NOT NULL, "not_after" INTEGER NOT NULL, "updated_at" INTEGER NOT NULL)` and `_acme_accounts ("directory" TEXT PRIMARY KEY NOT NULL, "credentials" BLOB NOT NULL, "updated_at" INTEGER NOT NULL)`. Both are in `PRIVATE_TABLES` and `WRAPPED` (label `WrapLabel::Tls`, text `ferrobase/1/wrap/tls`; the associated data is the table and the row key: a key or a credential cannot move to another name or directory) and, NEW, in `KEYED_TABLES` (a database with a stored certificate keeps its master key; `reset-secrets` deletes the rows). The key is the PKCS #8 DER of the private key; the credentials are the JSON text of `AccountCredentials` (fact B3); the chain is PEM text in clear (it is public); `not_after` and `updated_at` are milliseconds. Each write seals on the writer with the master key of that moment and writes the key binding in the same transaction (the model of `_secrets`, fact F15). No row of `_auth_events` (a certificate is not auth state); one `info` log line `tls_certificate_stored` with the name — the spec's tables, label and `WRAPPED`; `KEYED_TABLES` because a database with a sealed key under one master key must not get a new random master key at a start — after `reset-secrets` each certificate is issued again (the rate limits of Let's Encrypt; see "For the owner").
14. Ruling: one certificate for each entry of `tls.domains` (the row name is the domain), one order for each certificate, a new ECDSA P-256 key (`rcgen::KeyPair::generate`) for each order, the CSR made by `rcgen` for that one name. A chain that the service gives is checked before it is stored or served: it parses, its first certificate names the domain in its subject alternative names, its key matches the private key (`CertifiedKey::keys_match`), and its `not_after` is after now; else the order fails (`TlsError::BadChain`) — the resolver picks by name with no SAN search; a failed name does not hold the others — more orders than one certificate with many names (rate limits: 300 new orders per 3 hours at Let's Encrypt).
15. Ruling: one ACME account for each directory URL, made at the first order and kept sealed in `_acme_accounts`. `NewAccount { contact: ["mailto:<tls.acme.email>"] or [], terms_of_service_agreed: true, only_return_existing: false }`. Setting `tls.mode = acme` is the operator's agreement to the terms of the ACME service; the README says so and names the terms of Let's Encrypt — an account is needed for each order — a deployment agrees to the terms by a setting (see "For the owner").
16. Ruling: renewal. The renewal time of a certificate is `not_after − (not_after − not_before) / 3` (one third of its life left; 30 days of a 90-day certificate). At the start the service reads each stored row; a name with no row, or whose row is past its renewal time, or whose chain does not parse or does not match its name, is ordered at once. A failed order keeps the certificate that is served (when there is one), writes one `error` line (`event = "tls_renewal_failed"`, `code = <TlsError::code>`; a Sentry event with the static call site only, fact F19; the name is not a field), and tries again after 5 min, 10 min, 20 min, … at most 6 h, on the clock of the database, until it succeeds. A success writes one `info` line `tls_renewed` (the name, the new `not_after`) and resets the back-off — spec 11.2 — a certificate that cannot be renewed for its last third of life ends, and clients see the end (Sentry has the errors).
17. Ruling: one ACME order at a time in a process (a `tokio::sync::Mutex` of the service, waited for). The names are ordered in the order of `tls.domains` at the start — bounded load on the ACME service and on the challenges — a deployment with many domains waits for them one after the other.
18. Ruling: `Tls::certificate(&self, name) -> impl Future<Output = Result<watch::Receiver<Arc<CertifiedKey>>, TlsError>>`. `name` must be an entry of `tls.domains` (compared in lower case); another name is `TlsError::NotManaged`. The future waits until the name has its first certificate (or the service ends: `TlsError::Stopped`). The receiver then gets each renewed certificate. "A name below `tls.domains`" (spec 11.2) is read as "a name that `tls.domains` lists": no name outside the list gets a certificate — the spec's type; no order for a name that the operator did not list — a 3c listener on a new name needs its name in `tls.domains` (see "For the owner").
19. Ruling: the files mode. `tls.certFile` (a PEM chain, leaf first) and `tls.keyFile` (a PEM private key: PKCS #8, SEC1 or PKCS #1) are read with the checks of the configuration file (one link is followed, a link to a link is refused, the open does not wait, a regular file, at most 1 MiB, the owner is the user of the process or root) and in addition: the certificate file must not be writable by the group or others; the key file must have no bit for the group or others (mode `& 0o077 == 0`). The chain must cover each entry of `tls.domains` (a SAN equal to the name, or a wildcard SAN `*.<parent>` for a name of exactly one more label), its key must match the key file, and it must not be past its `not_after`: else the start stops with the path and the rule. Reload: each 5 minutes of the clock of the database, and at each SIGHUP, both files are read again; when their bytes differ from the bytes in use and pass the checks, the new certificate is served from the next handshake on (`info` line `tls_files_reloaded`); when they fail, the old certificate stays and one `error` line `tls_files_reload_failed` (code only) goes to Sentry. At each check, a certificate with less than a third of its life left gives one `warn` line `tls_files_cert_ends_soon`. The files mode stores nothing in the database — spec 11.2 (`tls.certFile`, `tls.keyFile`) and the brief (permission checks, a reload policy) — an operator who rotates the files sees the new certificate within 5 minutes, or at once with SIGHUP.
20. Ruling: `ferrobase-config` exports the checked read of the configuration file as `read_checked_file(path, what, rule)`, and `ConfigFile::read` uses it with `what = "configuration file"` (its messages do not change). The binary reads the two files of ruling 19 with it — one implementation of the link, FIFO, owner and mode checks — the config crate gains a public function.
21. Ruling: the stop of `serve`. The `Tls` service ends before the control socket stops: its renewal tasks and the files check end, and an order in progress is dropped (its challenge is withdrawn; the next start orders again). The TLS and HTTP-01 listeners stop with the server (their accept tasks end when the listener is dropped), as the loopback listener does — no order writes after the database closes — an order that was nearly done is lost.
22. Ruling: the ready line of `serve` gets `"tls": {"port": <bound port of the first address of tls.bind>, "httpPort": <bound port or null>}` when `tls.mode` is on, and nothing more otherwise (the tests read the free ports from it). `url` stays the loopback URL — the tests and the supervisor read one line — a new member of a JSON line.
23. Ruling: the test ACME server (`ferrobase_tls::test_acme::AcmeServer`, feature `test-support`). It serves HTTPS on `127.0.0.1:0` with a server certificate of its own `rcgen` CA (the "directory CA"; the test gives its root to the client) and signs the issued certificates with a second `rcgen` CA (the "issuing CA", whose root the test uses to check a served chain). It implements the directory, `newNonce`, `newAccount`, `newOrder`, the authorization (POST-as-GET), the challenge (`tls-alpn-01`, `http-01`), `finalize`, the order (POST-as-GET) and the certificate (POST-as-GET). It checks each JWS: a fresh nonce used once, the `url` of the protected header equal to the URL of the request, `jwk` for `newAccount` and `kid` of a known account else, and the ES256 signature (`p256`, fact B8). At a challenge POST it validates at once, by a real connection to the address that the test routed for the name (`route(name, addr)`; a challenge of a name with no route waits for the route): TLS-ALPN-01 connects with SNI = the name and ALPN `[acme-tls/1]`, requires `acme-tls/1`, a self-signed leaf whose only SAN is the name, and a critical `id-pe-acmeIdentifier` extension whose value is the SHA-256 of `<token>.<thumbprint of the account key>` (RFC 8737); HTTP-01 sends `GET /.well-known/acme-challenge/<token>` with `Host: <name>` and requires the key authorization. The issued certificate has `not_before` = the server's clock and `not_after` = `not_before + life` (default 90 days; `set_life`). Knobs: `fail_next(Step, times)` (a `Step` answers `500` with an ACME problem), `issued()` (each issued leaf: name, serial, `not_after`), `validations(kind)`, `accounts()`, `refused()` (the count of refused JWS) — spec 11.2 ("the subset of RFC 8555 that the flow uses, with a CA of `rcgen` … checks the TLS-ALPN-01 answer by a real connection") — about 600 lines of test code.
24. Ruling: no secret leaves the TLS code. No log line, error, `Debug` text or answer holds a private key, the bytes of a key file, an account credential or its JSON, a JWS, a nonce, an ACME URL, a key authorization or `tls.acme.email`. `TlsError` has fixed texts with at most a domain name or a path of the configuration (never in a Sentry field: a Sentry line has `event` and `code` only). `Debug` of each type that holds a key or a credential is hand-written — spec 8.1 and the lessons of 1e-4 — none.
25. Ruling: `dev` does not change. Its TLS listener keeps the handshake limit only (fact F5); this plan reports it and does not fix it (a LAN listener of a development machine; see "For the owner") — scope — a slow client on the LAN of a dev server can hold a connection.
26. Ruling: the first test that reaches `serve` from a peer that is not loopback (Task 8, test V1) connects to the host's own address that is not loopback (fact B9: the local address of a UDP socket connected to `192.0.2.1:9`) on the TLS port and on `tls.httpPort`. A host with no such address fails the test with a message that names the need; the test is never skipped — the open risk of the plain HTTP plan (its fact F15) — a CI runner with no address that is not loopback fails (see "Open risks").
27. Ruling: the test seam of `serve` is one hidden flag `--test-acme-root <path>` (feature `test-support`): the PEM roots of the ACME client in place of the system roots. `tls.acme.directory` with an `https` URL is a normal key value, so a test points `serve` at the test ACME server with the key and this flag — no other test path in the product — none.

## For the owner

These decisions are hard to reverse or depart from the spec. Each is decided above; the owner can veto.

1. Ruling 6: the new key `tls.bind` (default `0.0.0.0` and `::`), the key names and defaults of section 11.2, the values `letsencrypt` and `staging` of `tls.acme.directory`, `tls.port = 0` as a free port, and the env names `FERROBASE_TLS_*`.
2. Ruling 2: `instant-acme` with the feature `ring` only (spec 14 says also `hyper-rustls`): all ACME traffic goes through our owned `reqwest` client.
3. Ruling 13: `_tls_certs` and `_acme_accounts` are also in `KEYED_TABLES` (spec 11.2 names `WRAPPED` only): `reset-secrets` deletes the certificates and the account, and the next start orders again. The stored formats: the columns above, the key as sealed PKCS #8 DER, the credentials as sealed JSON.
4. Ruling 11: the reconciliation of spec 11.2: port 80 (HTTP-01) answers the challenge, then 403 `insecure_transport` to each request with a session from a refused peer, then 308 to HTTPS for each other request; it never serves the app.
5. Ruling 14: one certificate and one order for each domain (not one certificate for all names).
6. Ruling 15: `tls.mode = acme` agrees to the terms of the ACME service, with no separate key.
7. Ruling 18: `Tls::certificate(name)` gives only names that `tls.domains` lists.
8. Ruling 10: HSTS on each answer of `serve` with `tls.mode` on (also the loopback listener and port 80), `max-age=31536000` only.
9. Ruling 19: the files mode needs a key file with no group or other bits, and checks the files each 5 minutes and at SIGHUP.
10. Ruling 25: the dev TLS listener keeps no head limit after its handshake (not fixed here).
11. Checklist: Let's Encrypt staging (Task 9 writes the steps into the README: a host with a public name, `tls.acme.directory = "staging"`, ports 443 and 80 open, `CAP_NET_BIND_SERVICE`, one start, `curl --cacert` of the staging roots, a renewal by a short `not_after` is not possible on staging: check the renewal time in the log).

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e8`, branch `services-1e-tls`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase`, `/Users/nas/code/ferrobase-1e7` or another worktree (the scratch manifest of Task 1 is in `$TMPDIR` and is deleted). Start no container: the test ACME server runs in the process of the test.
- Edit files only with the Edit and Write tools, or `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment. Only Task 1 uses the network (one `cargo fetch` of `instant-acme`, fact F3); each later command works offline.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error, `false`, `None`), sees the assertion fail, and then writes the code. `todo!()` is not permitted.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F18). A test waits on an event: an answer, a handshake result, a watch value, a count of the test ACME server, a log line, a ready line, a process exit. Time moves only on a `TestClock` that the test moves (a renewal time, a back-off, a files check, an ACME poll). A limit of the listener in a test is `Duration::ZERO` (the cut case: no head is ever sent) or an hour (the twin), never a short real time. No random test input: a key or a serial is random by design; a test checks its form and that two values differ. A test server binds `127.0.0.1:0` (the one exception is V1 of Task 8, ruling 26). No test sets an env variable of its own process (`set_var` is `unsafe` in edition 2024): a child process gets its env with `Command::env`. Each task states these rules again in its line "Test rules".
- **Log captures in tests.** A test that reads log lines uses `ferrobase_testlog::capture` after `ferrobase_testlog::keep_call_sites_open()`, and asserts only lines with its own marker. A test of a child process reads its stderr through a channel.
- **Private directories and files in tests.** A data directory or a directory of test files is a `tempfile::tempdir()` with mode 0700 set by the test; a configuration file, a key file or a certificate file that a test writes has mode 0600 set by the test (`std::fs::set_permissions(path, Permissions::from_mode(0o600))`): the umask of the Linux build machine is 002.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass without the fault (and the reverse).
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path (tests may use them; an `#[expect(…, reason = …)]` is permitted where the dev TLS code has one, for the deprecated `ring` provider). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`. `rcgen::CustomExtension::new_acme_identifier` asserts its length (fact F8): it is called only with a `[u8; 32]`.
- **SQL text is never built from a variable.** Each statement of this plan is a static text with bound values (`?1`, …). The `WRAPPED` entries are constants (fact F14).
- **No secret in a log line, an error message, a `Debug` text, an answer or the output** (ruling 24). Sentry gets only the static call site and the fields `event` and `code`.
- **Every owned `reqwest` client** has `.no_proxy()`, `.redirect(reqwest::redirect::Policy::none())`, a connect time-out and a deadline for the whole exchange, and `.http1_only()`. A `reqwest` error, a URL, a key and an account credential are never formatted.
- **Each new `ferrobase-data` `pub fn` that opens a connection** gets a row in `ENTRIES` of `crates/ferrobase-data/tests/authority.rs`. This plan adds none (fact F17); a task that adds one adds its row.
- **Dependencies.** A dependency goes in with the first task whose code (a library, a binary or a test target that the task adds) uses it: an unused dependency fails the deny run. A workspace line goes in with its first user.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red.
- No backward compatibility and no upgrade path: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features <the test-support list of main after 1e-7>,ferrobase-tls/test-support -- -D warnings` (the list is written in fact B1 by Task 1: each `<crate>/test-support` of the workspace); `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`.
- **Full suites only at the end of the plan** (Task 9), run by the controller on the Linux machine. A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack, a leak or a loss of a certificate, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A client that ends the TLS handshake and then sends no head, or a head one byte at a time, or the preface of HTTP/2.** The connection is cut by the head limit or the preface check, as on the loopback listener; a normal HTTP/1.1 request on the same listener is answered. [Task 3: L3, L4; Task 8: V4]
2. **A request with a bearer, a sign-in or a `/ws` upgrade over plain HTTP to port 80 from a peer that is not loopback.** 403 `insecure_transport`, never a redirect; the same request over the TLS port from the same peer passes the rule (the marker), and a request with no session on port 80 is redirected to an allowed host only. [Task 7: H1, H2, H3; Task 8: V1, V2]
3. **A renewal that fails (the ACME service answers 500, a validation fails, the chain does not match its key).** The certificate in use stays served, the error reaches Sentry with the call site only, the next try is at the back-off time on the clock, and a later success replaces the certificate for new handshakes and for `certificate(name)` receivers. [Task 6: R3, R4, R5]
4. **A handshake with an unexpected name or ALPN** (no SNI, an unknown SNI, `acme-tls/1` with no live challenge, `acme-tls/1` beside `http/1.1`, only `h2`). The first domain, an abort, an abort, the real certificate, an abort. [Task 3: L1, L2; Task 1: fact B5]
5. **A key file that others can read, a link to a link, a FIFO, a chain of another name, or a key of another chain in files mode, at the start and at a reload.** The start stops with the path and the rule; a reload keeps the old certificate and logs an error. [Task 6: F1, F2, F3; Task 7: G3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-tls/{Cargo.toml,src/lib.rs,src/error.rs,src/certified.rs,tests/facts_1e8.rs,tests/certified.rs}` | `Cargo.toml`, `Cargo.lock`, the facts file |
| 2 | `crates/ferrobase-auth/src/tls_store.rs`, `crates/ferrobase-auth/tests/tls_store.rs` | `crates/ferrobase-auth/src/{secrets.rs,schema.rs,lib.rs}`, `crates/ferrobase-auth/tests/{schema.rs,rotate_master.rs,secrets.rs}` |
| 3 | `crates/ferrobase-tls/src/{resolver.rs,listener.rs}`, `crates/ferrobase-tls/tests/listener.rs` | `crates/ferrobase-tls/{Cargo.toml,src/lib.rs}`, `Cargo.toml` (nix `net`), the facts file |
| 4 | `crates/ferrobase-tls/src/test_acme.rs`, `crates/ferrobase-tls/tests/test_acme.rs` | `crates/ferrobase-tls/{Cargo.toml,src/lib.rs}`, `Cargo.toml` (`p256` features), the facts file |
| 5 | `crates/ferrobase-tls/src/{acme_http.rs,acme.rs,store.rs}`, `crates/ferrobase-tls/tests/acme.rs` | `crates/ferrobase-tls/{Cargo.toml,src/lib.rs,src/error.rs}` |
| 6 | `crates/ferrobase-tls/src/service.rs`, `crates/ferrobase-tls/tests/{service.rs,files_mode.rs}` | `crates/ferrobase-tls/src/{lib.rs,resolver.rs,error.rs}` |
| 7 | `crates/ferrobase/src/{tls_settings.rs,tls_http.rs}`, `crates/ferrobase/tests/tls_keys.rs` | `crates/ferrobase-config/src/{file.rs,lib.rs}`, `crates/ferrobase-config/tests/file.rs`, `crates/ferrobase/src/{serve_settings.rs,config_command.rs,lib.rs,main.rs,http.rs}`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}` |
| 8 | `crates/ferrobase/src/tls_service.rs`, `crates/ferrobase/tests/{tls_serve.rs,common/tls.rs}` | `crates/ferrobase/src/{lib.rs,main.rs}`, `crates/ferrobase/Cargo.toml`, the facts file |
| 9 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_tls::{TlsError, provider}`, `certified::{Certified, parse_chain_and_key, validity, renew_at, covers}` | Task 1 | 3, 5, 6, 7, 8 |
| `ferrobase_auth::tls_store::{StoredCert, load_certs, save_cert, load_account, save_account}`, `WrapLabel::Tls` | Task 2 | 8 |
| `ferrobase_tls::resolver::{CertResolver, ACME_TLS_ALPN}`, `listener::{TlsListener, ListenerLimits, server_config, bind_all}` | Task 3 | 4, 6, 8 |
| `ferrobase_tls::test_acme::{AcmeServer, Step, Issued, Hold}` (with `hold`, `stay_processing`, `misissue_next`, `requests`) | Task 4 | 5, 6, 8 |
| `ferrobase_tls::acme_http::{OwnedClient, Roots}`, `acme::{AcmeConfig, ChallengeKind, Challenges, issue}`, `store::{CertStore, CertRow, MemoryStore}` | Task 5 | 6, 8 |
| `ferrobase_tls::service::{Tls, TlsConfig, Mode, FileSource, TlsGuard}` (test-support: `Tls::{renewals_waiting, failures}`; Task 3's `TlsListener::started_watch`) | Task 6 | 8 |
| `ferrobase_config::{read_checked_file, FileRule}`, `ferrobase::tls_settings::{TlsSettings, TlsModeSetting}`, `ferrobase::tls_http::{tls_router, hsts_layer, http01_router}` | Task 7 | 8 |
| `ferrobase::tls_service::{start_tls, AuthCertStore}` | Task 8 | 9 |

---

### Task 1: The facts, the fetch, the crate, and the parse of a certificate **[Security]**

**Files:**
- Create: `crates/ferrobase-tls/Cargo.toml`, `crates/ferrobase-tls/src/lib.rs`, `crates/ferrobase-tls/src/error.rs`, `crates/ferrobase-tls/src/certified.rs`, `crates/ferrobase-tls/tests/facts_1e8.rs`, `crates/ferrobase-tls/tests/certified.rs`
- Modify: `Cargo.toml` (the workspace line `instant-acme`, added in Task 5 with its first user; Task 1 adds no line that no code uses), `Cargo.lock`, `docs/plans/2026-12-14-services-1e-tls-facts.md` (answers B1 to B5)

**Interfaces:**
- Consumes: facts F1 to F9, F20, F21.
- Produces:

```rust
// crates/ferrobase-tls/src/lib.rs
//! TLS of `serve` (part 1e-8): certificates, the listener, ACME and the renewal.
pub mod certified;
pub mod error;
pub use error::TlsError;

/// The crypto provider of TLS: `ring`, with its default suites and key exchange groups (as dev TLS, fact F5).
#[expect(deprecated, reason = "rustls 0.23.48 marks the ring provider deprecated because it has no post-quantum key exchange; the workspace pins ring and no aws-lc-rs")]
#[must_use]
pub fn provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    std::sync::Arc::new(rustls::crypto::ring::default_provider())
}

// crates/ferrobase-tls/src/error.rs
/// Why a TLS step failed. Each text is fixed; it holds at most a domain name or a path of the configuration (ruling 24).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TlsError {
    #[error("the certificate chain cannot be read")] Chain,
    #[error("the private key cannot be read")] Key,
    #[error("the private key does not match the certificate")] KeyMismatch,
    #[error("the certificate does not name {0}")] NotNamed(String),
    #[error("the certificate has ended")] Ended,
    #[error("the system gave no key")] KeyGen,
    // Later tasks add their variants (each with a fixed text).
}
impl TlsError {
    /// The fixed code (`chain`, `key`, `key_mismatch`, `not_named`, `ended`, `key_gen`, …) for the field `code` of a log
    /// line (the only text field that Sentry gets).
    #[must_use]
    pub fn code(&self) -> &'static str;
}

// crates/ferrobase-tls/src/certified.rs
/// A certificate that the resolver can serve, with its validity in milliseconds.
#[derive(Clone)]
pub struct Certified {
    pub key: std::sync::Arc<rustls::sign::CertifiedKey>,
    pub not_before_ms: i64,
    pub not_after_ms: i64,
}
impl std::fmt::Debug for Certified { /* hand-written: the times only, never the key */ }
/// Parses a PEM chain (leaf first) and a private key (DER of PKCS #8, SEC1 or PKCS #1), checks that the key matches the
/// leaf, and reads the validity of the leaf.
///
/// # Errors
/// `Chain` (no certificate, a bad PEM, a leaf that does not parse), `Key`, `KeyMismatch`.
pub fn parse_chain_and_key(chain_pem: &[u8], key_der: rustls_pki_types::PrivateKeyDer<'static>) -> Result<Certified, TlsError>;
/// The first private key of a PEM text (PKCS #8, SEC1 or PKCS #1).
///
/// # Errors
/// `Key`.
pub fn key_from_pem(pem: &[u8]) -> Result<rustls_pki_types::PrivateKeyDer<'static>, TlsError>;
/// The validity of the leaf of `certified` in milliseconds (`not_before`, `not_after`).
pub fn validity(leaf: &rustls_pki_types::CertificateDer<'_>) -> Result<(i64, i64), TlsError>;
/// The renewal time: one third of the life left (ruling 16). Saturates; never panics.
#[must_use]
pub fn renew_at(not_before_ms: i64, not_after_ms: i64) -> i64;
/// True when a SAN of the leaf is `name`, or `*.<parent>` where `name` is exactly one label more than `<parent>`
/// (ruling 19). Compared in ASCII lower case.
pub fn covers(leaf: &rustls_pki_types::CertificateDer<'_>, name: &str) -> Result<bool, TlsError>;
```

**Rules:**
- `crates/ferrobase-tls/Cargo.toml`: `publish = false`, `[lints] workspace = true`, `[features] test-support = []`; dependencies `rustls`, `rustls-pki-types`, `x509-parser`, `thiserror`; dev-dependencies `rcgen`, `tokio-rustls`, `tokio` (workspace), `time`.
- `parse_chain_and_key`: `CertificateDer::pem_slice_iter(chain_pem)` (fact F8), each item `Ok` else `Chain`; at least one certificate; `CertifiedKey::from_der(chain, key_der, &provider())` (fact F7): a key error is `Key`; `keys_match()` must be `Ok` else `KeyMismatch`; `validity` of the leaf. The text of a `rustls` error is not kept.
- `validity`: `x509_parser::parse_x509_certificate(leaf)`, `validity().not_before.timestamp()` and `not_after` in seconds, times 1 000 with `checked_mul` (an overflow is `Chain`).
- `renew_at(b, a)`: `a - (a.saturating_sub(b)).max(0) / 3`, with `saturating_sub` throughout.
- `covers`: the SAN extension's `DNSName` entries; a wildcard only as the whole first label (`*.example.com` covers `a.example.com`, not `example.com` or `a.b.example.com`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (an `rcgen` key is random by design: the tests check forms, never key bytes).

- [ ] **Step 1: The facts.** Answer B1: run `git fetch` is not needed (a local main); run `git log --oneline main -20` and look for the merge of 1e-7 (`push:` commits and a merge of its branch). When 1e-7 is not in main, stop and report (ruling 5). Else run `git rebase main`, solve each conflict in the documents (none is expected: this branch holds only the two plan files at this point), and write the main commit and the result into B1, with the list of `--features …/test-support` of each crate of the workspace for the Global Constraints. Make the scratch manifest of B2 in `$TMPDIR/ferrobase-1e8-fetch/` (`[package] name = "fetch-1e8"`, `edition = "2024"`, the dependency of B2, an empty `src/lib.rs`), run `CARGO_HOME=$HOME/code/vendor/cargo cargo fetch --manifest-path $TMPDIR/ferrobase-1e8-fetch/Cargo.toml` (the network is needed this one time, fact F3; when it is not there, stop and report), read the scratch `Cargo.lock`, answer B2. Read the vendored source of `instant-acme` 0.8.6 (`$HOME/code/vendor/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/instant-acme-0.8.6/src/`) and answer B3 and B4. Delete the scratch directory. When B4 shows that `HttpClient` cannot be implemented with no `hyper-rustls` (a type behind the feature), stop and report (ruling 2).

- [ ] **Step 2: Write the failing tests.**
  - `crates/ferrobase-tls/tests/facts_1e8.rs`: **`b5_alpn_and_acme_identifier`** (fact B5). The server and client run in the process over a `tokio::io::duplex` pair with `tokio_rustls`; the certificates come from `rcgen` with a CA of the test. Write the results into B5.
  - `crates/ferrobase-tls/tests/certified.rs` (helper `issue(names, not_before, not_after) -> (chain_pem, key_der)` with an `rcgen` CA of the test):
    - **C1 `a_chain_and_its_key_parse`:** a leaf and its CA in one PEM text: `parse_chain_and_key` gives a `CertifiedKey` with a chain of 2 and the times of the leaf in ms.
    - **C2 `faults_are_refused`:** an empty text (`Chain`), a text with no `CERTIFICATE` block (`Chain`), a cut PEM (`Chain`), the key of another leaf (`KeyMismatch`), a key of random bytes (`Key`). The `Display` and `Debug` of each error hold no byte of the key (a marker: the test key's PEM text is searched in `format!("{error} {error:?}")` and in `format!("{certified:?}")` of C1).
    - **C3 `the_renewal_time`:** `renew_at(0, 90 days) == 60 days`; `renew_at(10, 10) == 10`; `renew_at(20, 10) == 10` (a bad order never goes past `not_after`); `renew_at(i64::MIN, i64::MAX)` does not panic.
    - **C4 `covers`:** a leaf with SANs `a.example.com` and `*.b.example.com`: covers `a.example.com`, `A.Example.com`, `x.b.example.com`; not `b.example.com`, `y.x.b.example.com`, `example.com`.
    - **C5 `key_from_pem`:** PKCS #8, SEC1 (`EC PRIVATE KEY`) and a text with a certificate first then the key: each gives a key; a text with no key is `Key`.

- [ ] **Step 3: Add the crate with wrong bodies** (`parse_chain_and_key` gives `Err(Chain)`, `renew_at` gives `0`, `covers` gives `Ok(false)`, `key_from_pem` gives `Err(Key)`), add `crates/ferrobase-tls` to the build (the workspace `members = ["crates/*"]` takes it), run `cargo test -p ferrobase-tls` — Expected: FAIL on the assertions (B5 passes: it uses only the crates).

- [ ] **Step 4: Implement** by the rules.

- [ ] **Step 5: Run** `cargo test -p ferrobase-tls` — Expected: PASS. Then the last commands of the Global Constraints.

- [ ] **Step 6: Commit** with the security checks in the body (C2: a key of another chain is refused; no key byte in an error or `Debug`):

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-tls docs/plans/2026-12-14-services-1e-tls-facts.md
git commit -m "tls: the crate ferrobase-tls with the parse of a certificate and its renewal time"
```

### Task 2: The sealed tables of TLS in auth **[Security]**

**Files:**
- Create: `crates/ferrobase-auth/src/tls_store.rs`, `crates/ferrobase-auth/tests/tls_store.rs`
- Modify: `crates/ferrobase-auth/src/secrets.rs` (`WrapLabel::Tls`, `WRAPPED`, `KEYED_TABLES`), `crates/ferrobase-auth/src/schema.rs` (`PRIVATE_TABLES`, `TABLES`), `crates/ferrobase-auth/src/lib.rs` (`pub mod tls_store;`), `crates/ferrobase-auth/tests/{schema.rs,rotate_master.rs,secrets.rs}` (the lists and counts that change)

**Interfaces:**
- Consumes: facts F14 to F17.
- Produces:

```rust
// crates/ferrobase-auth/src/secrets.rs
pub enum WrapLabel { /* … */ ConfigSecret, /// Encrypts the private keys of `_tls_certs` and the credentials of `_acme_accounts` (part 1e-8).
    Tls }
// ALL: [WrapLabel; 7]; index 6; text "ferrobase/1/wrap/tls".
// WRAPPED gets, after `_secrets`:
//   Wrapped { table: "_tls_certs", key_column: "name", value_column: "key", label: WrapLabel::Tls, bound_columns: &[] },
//   Wrapped { table: "_acme_accounts", key_column: "directory", value_column: "credentials", label: WrapLabel::Tls, bound_columns: &[] },
// KEYED_TABLES: [&str; 9] = [… "_secrets", "_tls_certs", "_acme_accounts"];

// crates/ferrobase-auth/src/tls_store.rs
/// One stored certificate. `Debug` prints the name, the length of the chain and `not_after`, never the key.
pub struct StoredCert {
    pub name: String,
    pub chain_pem: String,
    /// The PKCS #8 DER of the private key, opened.
    pub key_der: zeroize::Zeroizing<Vec<u8>>,
    pub not_after_ms: i64,
    pub updated_at_ms: i64,
}
/// Each stored certificate, opened with the master key. A row that does not open is left out and named in the second
/// list (its name only), so the service orders that name again.
///
/// # Errors
/// `storage` when the table cannot be read.
pub fn load_certs(auth: &Auth) -> AuthResult<(Vec<StoredCert>, Vec<String>)>;
/// Stores (insert or replace) one certificate: sealed on the writer, with the key binding, in one write.
///
/// # Errors
/// `invalid_request` for an empty name or chain, or a key of more than 16 KiB; `storage`.
pub fn save_cert(auth: &Auth, name: &str, chain_pem: &str, key_der: &[u8], not_after_ms: i64) -> AuthResult<()>;
/// The stored credentials (the JSON text) of the account of `directory`, opened; `None` when there is no row.
///
/// # Errors
/// `storage` when the row cannot be read or does not open.
pub fn load_account(auth: &Auth, directory: &str) -> AuthResult<Option<zeroize::Zeroizing<String>>>;
/// Stores the credentials of the account of `directory` (insert or replace), sealed, with the key binding.
///
/// # Errors
/// `invalid_request` for an empty directory or credentials of more than 64 KiB; `storage`.
pub fn save_account(auth: &Auth, directory: &str, credentials: &str) -> AuthResult<()>;
```

**Rules:**
- `TABLES` gets, after `_secrets` (and after `_push_devices` of 1e-7):
  ```sql
  CREATE TABLE IF NOT EXISTS "_tls_certs" (
      "name" TEXT PRIMARY KEY NOT NULL, "chain" TEXT NOT NULL, "key" BLOB NOT NULL, "not_after" INTEGER NOT NULL,
      "updated_at" INTEGER NOT NULL
  ) STRICT;
  CREATE TABLE IF NOT EXISTS "_acme_accounts" (
      "directory" TEXT PRIMARY KEY NOT NULL, "credentials" BLOB NOT NULL, "updated_at" INTEGER NOT NULL
  ) STRICT;
  ```
  `PRIVATE_TABLES` gets `"_tls_certs"` and `"_acme_accounts"` at its end.
- The reads follow `Secrets::get` (fact F15): `auth.db.auth_read`, the static statements `SELECT name, chain, key, not_after, updated_at FROM _tls_certs ORDER BY name` and `SELECT credentials FROM _acme_accounts WHERE directory = ?1`, the open with `master.wrap_key(WrapLabel::Tls).open("_tls_certs", name.as_bytes(), &sealed)` (row key = the name; for an account, the table `_acme_accounts` and the directory), and one retry when `auth.master()` changed between the read of the key and of the row. A certificate row that does not open goes in the second list of `load_certs` and gives one `warn` line `tls_row_does_not_open` (code only); an account row that does not open is a `storage` error with a fixed text.
- The writes follow `Secrets::set`: `auth.db.system_write(Vec::new(), move |tx| { let master = service.master(); seal; master.binding().write(tx)?; INSERT … ON CONFLICT (name) DO UPDATE SET … })` with static text; `updated_at` is `auth.timer.now_ms()`. No `_auth_events` row (ruling 13). One `info` line `tls_certificate_stored` (`name`) or `acme_account_stored` (no field).
- `Debug` of `StoredCert` is hand-written. No log line holds a key, a chain or credentials.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each test opens its own `TestAuth` (its 0700 data directory).

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-auth/tests/tls_store.rs` (feature `test-support`; the helper of `config_secrets.rs` for a `TestAuth`):
  - **S1 `a_certificate_round_trips_sealed`:** `save_cert(auth, "a.example", CHAIN, KEY, 1_000)`, then `load_certs` gives one row with the same chain, key and `not_after`, and an empty second list. A raw read of the `key` column through `auth.database()` in the auth scope does not hold the bytes of `KEY` (a window search).
  - **S2 `a_key_cannot_move_to_another_name`:** two rows `a.example` and `b.example`; a raw `UPDATE` (in the auth scope) that copies the `key` of `a` into `b`: `load_certs` gives `a` only, and `b.example` in the second list. The twin: before the copy, both open.
  - **S3 `an_account_round_trips_sealed`:** `save_account(auth, DIR, CREDS)`, `load_account(auth, DIR) == Some(CREDS)`, `load_account(auth, OTHER) == None`; the raw `credentials` column does not hold `CREDS`; a copy of the row to another directory does not open (`storage`).
  - **S4 `server_code_cannot_read_the_tables`:** a raw read of `_tls_certs` and of `_acme_accounts` outside the auth scope is refused by the guard (the model of `raw_sql_cannot_read_secrets`). The twin: a raw read of a public table passes.
  - **S5 `no_value_in_a_log_or_debug`:** with `ferrobase_testlog::capture`, a save and a load of a certificate and of an account: no line holds `KEY` (as hex and as base64), `CREDS`, or the chain; `format!("{:?}", stored)` holds the name and not the key.
  - In `crates/ferrobase-auth/tests/rotate_master.rs`: **S6 `rotate_master_key_keeps_tls`:** a certificate and an account stored, a rotation, then both load with the new key and are the same.
  - In `crates/ferrobase-auth/tests/secrets.rs` (or the file of `reset_secrets_deletes_secrets`): **S7 `reset_secrets_deletes_tls` and `a_database_with_only_a_certificate_keeps_its_key`** (the model of the `_secrets` tests).
  - Update the lists of `crates/ferrobase-auth/tests/schema.rs` (each private table) and the label list test of `secrets.rs` (`WrapLabel` texts) where they name each table or label.

- [ ] **Step 2: Add the names with wrong bodies** (`load_certs` gives two empty lists, `load_account` gives `None`, `save_*` give `Ok(())` and write nothing; the tables, label and lists are not yet changed), run `cargo test -p ferrobase-auth --features test-support --test tls_store --test rotate_master --test secrets --test schema` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** the command of step 2 and `cargo test -p ferrobase-auth --features test-support --test config_secrets --test config_secrets_table --test guard` — Expected: PASS. Known-breakable: `schema.rs`, `secrets.rs`, `rotate_master.rs` (the counts of `WRAPPED`, `KEYED_TABLES`, `PRIVATE_TABLES`). Then the last commands.

- [ ] **Step 5: Commit** with the security checks (S1, S3: sealed; S2: no move; S4: the guard; S5: no leak; S6, S7: rotation and reset):

```bash
git add crates/ferrobase-auth
git commit -m "auth: the sealed private tables _tls_certs and _acme_accounts"
```

### Task 3: The resolver and the TLS listener **[Security]**

**Files:**
- Create: `crates/ferrobase-tls/src/resolver.rs`, `crates/ferrobase-tls/src/listener.rs`, `crates/ferrobase-tls/tests/listener.rs`
- Modify: `crates/ferrobase-tls/Cargo.toml` (`tokio`, `tokio-rustls`, `axum`, `ferrobase-sync`, `nix` (Unix, feature `net`), `tracing`), `crates/ferrobase-tls/src/lib.rs`, `Cargo.toml` (only when a workspace line needs a feature), the facts file (B6, B7)

**Interfaces:**
- Consumes: Task 1 (`Certified`, `provider`); facts F5 to F7, F21.
- Produces:

```rust
// crates/ferrobase-tls/src/resolver.rs
/// The ALPN protocol of TLS-ALPN-01 (RFC 8737).
pub const ACME_TLS_ALPN: &[u8] = b"acme-tls/1";
/// The resolver of the listener (ruling 12). Cheap to clone (an `Arc` inside).
#[derive(Clone)]
pub struct CertResolver { /* names in order; for each a watch of Option<Certified>; the live validation certificates */ }
impl CertResolver {
    /// A resolver for `names` (the entries of `tls.domains`, in lower case, the first is the default), with no
    /// certificate yet.
    #[must_use]
    pub fn new(names: Vec<String>) -> CertResolver;
    /// A resolver that serves one certificate for each name of `names` (the files mode).
    #[must_use]
    pub fn single(names: Vec<String>, certified: Certified) -> CertResolver;
    /// Serves `certified` for `name` from the next handshake on. `false` for a name that is not managed.
    pub fn set(&self, name: &str, certified: Certified) -> bool;
    /// Replaces the one certificate of a resolver of `single` (the files reload).
    pub fn set_all(&self, certified: Certified);
    /// The certificate of `name` that is served now.
    #[must_use]
    pub fn current(&self, name: &str) -> Option<Certified>;
    /// A watch of the certificate of `name`; `None` for a name that is not managed.
    #[must_use]
    pub fn watch(&self, name: &str) -> Option<tokio::sync::watch::Receiver<Option<Certified>>>;
    /// Puts the validation certificate of a TLS-ALPN-01 challenge of `name` (until `withdraw`).
    pub fn put_challenge(&self, name: &str, key: std::sync::Arc<rustls::sign::CertifiedKey>);
    /// Removes the validation certificate of `name`.
    pub fn withdraw(&self, name: &str);
    /// The managed names, in order.
    #[must_use]
    pub fn names(&self) -> Vec<String>;
}
impl rustls::server::ResolvesServerCert for CertResolver { /* ruling 12 */ }
impl std::fmt::Debug for CertResolver { /* the names only */ }

// crates/ferrobase-tls/src/listener.rs
/// The limits of a listener.
#[derive(Debug, Clone, Copy)]
pub struct ListenerLimits {
    /// The longest time of one handshake (`serve`: 10 s).
    pub handshake: std::time::Duration,
    /// The limit of the first head after the handshake (`serve`: `ferrobase_sync::head_timeout::HEAD_TIMEOUT`).
    pub head: std::time::Duration,
    /// The connections in a handshake or waiting for the server (`serve`: 256).
    pub pending: usize,
}
impl ListenerLimits {
    /// The limits of `serve` (ruling 9).
    #[must_use]
    pub fn serve() -> ListenerLimits;
}
/// The server config: `ring`, TLS 1.2 and 1.3, no client certificate, `resolver`, ALPN `[http/1.1, acme-tls/1]`.
///
/// # Errors
/// The protocol versions are refused by the provider.
pub fn server_config(resolver: CertResolver) -> Result<std::sync::Arc<rustls::ServerConfig>, TlsError>;
/// Binds each address on `port` (an IPv6 address with `IPV6_V6ONLY`; ruling 7). `default_bind` is true when the list
/// is the default of `tls.bind`: then an IPv6 address that the host cannot bind (`EAFNOSUPPORT`, `EADDRNOTAVAIL`) is
/// left out with one `warn` line `tls_ipv6_unavailable`. With `port` 0, the first bind picks the port and each other
/// address binds the same port.
///
/// # Errors
/// `TlsError::Bind(address)` for each other failure.
pub async fn bind_all(addresses: &[std::net::IpAddr], port: u16, default_bind: bool) -> Result<Vec<tokio::net::TcpListener>, TlsError>;
/// The type of the socket that the listener gives to axum.
pub type TlsIo = ferrobase_sync::head_timeout::HeadTimeoutIo<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>;
/// A listener of TLS streams over one or more TCP listeners (ruling 9).
pub struct TlsListener { /* … */ }
impl TlsListener {
    /// A listener on `tcp` with `config` and `limits`.
    #[must_use]
    pub fn new(tcp: Vec<tokio::net::TcpListener>, config: std::sync::Arc<rustls::ServerConfig>, limits: ListenerLimits) -> TlsListener;
    /// The handshakes that started (for tests).
    #[must_use]
    pub fn handshakes(&self) -> std::sync::Arc<std::sync::atomic::AtomicUsize>;
    /// A watch of the count of handshakes that started (feature `test-support`; test L5 waits on it).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn started_watch(&self) -> tokio::sync::watch::Receiver<usize>;
}
impl axum::serve::Listener for TlsListener { type Io = TlsIo; type Addr = std::net::SocketAddr; /* … */ }

// crates/ferrobase-tls/src/error.rs (new variants)
//   #[error("cannot listen on {0}")] Bind(std::net::SocketAddr),
//   #[error("the TLS settings are refused by the provider")] Config,   // code "config"; recorded change of fix round 1
//     (the error of `server_config`); `bind_all` also gives `Bind` when no listener was bound; `test-support` adds
//     `TlsListener::waiting_watch()` (the accept loops that wait for a free place).
```

**Rules:**
- `CertResolver::resolve(hello)`: read `hello.alpn()` into a `Vec<&[u8]>`. If the list is exactly `[ACME_TLS_ALPN]`: return the validation key of `hello.server_name()` (lower case) or `None`. Else: no server name → the current certificate of the first name; a server name → the current certificate of that name, or `None` for an unknown name. The single mode returns its one certificate for each managed name and for no name. Each read of a watch is `borrow().clone()`; no lock is held across an `await`.
- `TlsListener`: the model of `dev/tls.rs` (fact F5) with these changes: a `Vec` of TCP listeners (one accept task for each, all sharing one `mpsc` channel of `limits.pending` places; the place is reserved before the accept); no lists of peers; after `acceptor.accept(stream)` inside `tokio::time::timeout(limits.handshake, …)`: if `tls.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN)`, shut the stream down (`tokio::io::AsyncWriteExt::shutdown`, its result ignored with a `debug` line) and send nothing; else send `(HeadTimeoutIo::new(tls, limits.head), peer)`. `set_nodelay(true)` on each accepted TCP stream before the handshake (a failure is a `debug` line). Failed handshakes are `debug` lines with the peer and no other text.
- `bind_all`: `tokio::net::TcpSocket::new_v4()` / `new_v6()`; for v6 `nix::sys::socket::setsockopt(&socket, sockopt::Ipv6V6Only, &true)` (fact B7); `set_reuseaddr(true)`; `bind(SocketAddr::new(address, port))`; `listen(1024)`. With `port` 0: the first listener's port for the others.
- Each listener is served through `axum::serve(axum::serve::ListenerExt::tap_io(listener, keep as fn(&mut TlsIo)), router.into_make_service_with_connect_info::<SocketAddr>())` (fact B6). The `keep` function lives in `listener.rs` as `pub fn keep_socket(_: &mut TlsIo) {}` with a doc comment.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the limits of a test are `Duration::ZERO` (a cut that no head can beat) or 3 600 s (the twin), never a short real time; `HANG_GUARD` on failure paths only.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-tls/tests/listener.rs` (helpers: a test CA of `rcgen` that issues leaves for `a.example` and `b.example`; `serve(resolver, limits) -> SocketAddr` = `bind_all(&[127.0.0.1], 0, false)`, a `TlsListener`, and `axum::serve` of a router whose `GET /peer` answers the `ConnectInfo` peer; `client(roots, alpn, sni)` = a `tokio_rustls::TlsConnector` over a `TcpStream`; `get(stream, path) -> (status, body)` writes an HTTP/1.1 request by hand):
  - **Fact B6:** `b6_connect_info_reaches_the_handler`; answer B6. **Fact B7:** `b7_dual_stack_binds` (binds `0.0.0.0` and `::` on one free port with `bind_all`, default list); answer B7 for macOS.
  - **L1 `the_name_picks_the_certificate`:** SNI `a.example` gets the leaf of `a.example`, SNI `b.example` gets `b.example` (the peer certificate of the client's connection), no SNI (`ServerName::IpAddress`) gets `a.example`, SNI `c.example` fails the handshake. A name set after the start (`resolver.set`) is served at the next handshake. A name with no certificate yet fails the handshake.
  - **L2 `the_alpn_rules`:** ALPN `[acme-tls/1]` with a challenge of `a.example` put: the handshake gives the validation leaf and `acme-tls/1`, and the server closes the stream with no HTTP byte (a read gives EOF); ALPN `[acme-tls/1]` with no challenge: the handshake fails; ALPN `[acme-tls/1, http/1.1]` with a challenge put: the real leaf and `http/1.1`; ALPN `[h2]`: the handshake fails; ALPN `[http/1.1]` and no ALPN: `GET /peer` is 200. After `withdraw`, `[acme-tls/1]` fails again.
  - **L3 `the_head_limit_runs_after_the_handshake`:** limits `{handshake: 3 600 s, head: ZERO, pending: 4}`: a client that ends the handshake and sends nothing is cut (a read gives EOF or a reset) under `HANG_GUARD`. The twin: `head: 3 600 s`, the same client sends `GET /peer` and gets 200.
  - **L4 `the_handshake_limit`:** `handshake: ZERO`: a client that opens TCP and sends no `ClientHello` is closed. The twin: `handshake: 3 600 s`, a normal client gets 200.
  - **L5 `the_queue_is_bounded`:** `pending: 2`, `handshake: 3 600 s`. Two TCP clients connect and send nothing; a third client sends a full `ClientHello`. The test then closes the first silent client and waits for the third client's handshake to end (an event), then reads `handshakes()`: 3. The proof of the bound: the third handshake ended only after a place was free, so the test asserts, before it closes the first client, that the third client's handshake future is still pending after the server took two places (the listener exposes `handshakes()`: the test waits until it reads 2 by awaiting a `tokio::sync::watch` that the test-support build of the listener sends at each start of a handshake — add `TlsListener::started_watch()` under `#[cfg(feature = "test-support")]`). The twin: with `pending: 3`, the third handshake ends with no close.

- [ ] **Step 2: Add the names with wrong bodies** (`resolve` gives `None`; the listener sends the stream without the head guard and without the ALPN check), run `cargo test -p ferrobase-tls --test listener` — Expected: FAIL on the assertions of L1, L2, L3.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-tls` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks (L2: a validation certificate only for `acme-tls/1` alone, and the stream is closed; L3: the head limit after the handshake; L4, L5: bounded handshakes; L1: an unknown name aborts):

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-tls docs/plans/2026-12-14-services-1e-tls-facts.md
git commit -m "tls: the resolver and the TLS listener with ALPN rules and the head limit after the handshake"
```

### Task 4: The test ACME server

**Files:**
- Create: `crates/ferrobase-tls/src/test_acme.rs`, `crates/ferrobase-tls/tests/test_acme.rs`
- Modify: `crates/ferrobase-tls/Cargo.toml` (feature `test-support = ["dep:rcgen", "dep:p256", "dep:serde_json", "dep:data-encoding", "dep:sha2", "ferrobase-data/test-support"]`, each `dep:` an optional dependency; Task 5 makes `rcgen` and `serde_json` normal dependencies and drops their `dep:` entries), `crates/ferrobase-tls/src/lib.rs` (`#[cfg(feature = "test-support")] pub mod test_acme;`), `Cargo.toml` (`p256` gets `ecdsa`, fact B8), the facts file (B8)

**Interfaces:**
- Consumes: Task 1 (`provider`), Task 3 (`ACME_TLS_ALPN`); `ferrobase_data::{Clock, TestClock}`; facts F8, B8.
- Produces:

```rust
// crates/ferrobase-tls/src/test_acme.rs (feature `test-support`)
/// A step that `fail_next` can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step { NewAccount, NewOrder, Validation, Finalize, Certificate }
/// One issued leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued { pub name: String, pub serial: Vec<u8>, pub not_after_ms: i64 }
/// The test ACME server (ruling 23).
pub struct AcmeServer { /* … */ }
impl AcmeServer {
    /// Starts on 127.0.0.1:0 with `clock` (the times of the issued certificates) and a life of 90 days.
    pub async fn start(clock: std::sync::Arc<dyn ferrobase_data::Clock>) -> AcmeServer;
    /// The directory URL (`https://127.0.0.1:<port>/directory`).
    #[must_use]
    pub fn directory_url(&self) -> String;
    /// The root of the server certificate of the directory (for the client), DER and PEM.
    #[must_use]
    pub fn directory_root(&self) -> rustls_pki_types::CertificateDer<'static>;
    #[must_use]
    pub fn directory_root_pem(&self) -> String;
    /// The root of the issued chains (for the checks of a test).
    #[must_use]
    pub fn issuing_root(&self) -> rustls_pki_types::CertificateDer<'static>;
    /// Where the validation of `name` connects (TLS-ALPN-01 to `tls`, HTTP-01 to `http`). A validation of a name with no
    /// route waits for it.
    pub fn route(&self, name: &str, tls: Option<std::net::SocketAddr>, http: Option<std::net::SocketAddr>);
    /// The life of each next certificate.
    pub fn set_life(&self, life: std::time::Duration);
    /// The next `times` requests of `step` fail (`500` with an ACME problem; a failed `Validation` makes the challenge
    /// and the order `invalid`).
    pub fn fail_next(&self, step: Step, times: u32);
    /// Each issued leaf, in order.
    #[must_use]
    pub fn issued(&self) -> Vec<Issued>;
    /// A watch of the count of issued leaves (a test waits on it).
    #[must_use]
    pub fn issued_count(&self) -> tokio::sync::watch::Receiver<usize>;
    /// The validations that passed and failed, by kind (`tls-alpn-01`, `http-01`).
    #[must_use]
    pub fn validations(&self, kind: &str) -> (u32, u32);
    /// The accounts made.
    #[must_use]
    pub fn accounts(&self) -> usize;
    /// The requests refused for a bad JWS (a nonce used twice, a wrong url, an unknown kid, a bad signature).
    #[must_use]
    pub fn refused(&self) -> u32;
    /// The next request of `step` waits until the returned hold is released (`Hold::reached` resolves when it waits).
    pub fn hold(&self, step: Step) -> Hold;
    /// The next `times` POST-as-GET reads of an order that is `valid` answer `processing` with no certificate URL.
    pub fn stay_processing(&self, times: u32);
    /// The next finalize signs a leaf for `other.invalid` in place of the name of the order (a bad chain).
    pub fn misissue_next(&self);
    /// A watch of the count of requests that reached a handler (a test waits on it).
    #[must_use]
    pub fn requests(&self) -> tokio::sync::watch::Receiver<u64>;
}
/// A held step of the test ACME server (the model of the test S3 server's `Hold`).
pub struct Hold { /* … */ }
impl Hold {
    /// Resolves when the held request waits.
    pub async fn reached(&self);
    /// Lets the held request go on.
    pub fn release(self);
}
```

**Rules:**
- The server is an `axum` router served over `tokio_rustls` with the server certificate (SAN `127.0.0.1` as an IP) of the directory CA. Every handler is in this file. JSON with `serde_json::Value`; base64url with `data_encoding::BASE64URL_NOPAD`.
- The directory: `{"newNonce", "newAccount", "newOrder", "revokeCert", "keyChange", "meta": {"termsOfService": "https://127.0.0.1/terms"}}` (absolute URLs). `HEAD` and `GET` of `newNonce` give `Replay-Nonce` (a counter as text, never reused) and `Cache-Control: no-store`. Each answer has a fresh `Replay-Nonce`.
- A JWS (`application/jose+json`: `protected`, `payload`, `signature`): the protected header has `alg = ES256`, `nonce` (issued and not used: else `400 urn:ietf:params:acme:error:badNonce`, counted in `refused`), `url` equal to the request URL (else `400 unauthorized`), `jwk` (only `newAccount`) or `kid` (a known account URL). The signature is verified with `p256::ecdsa::VerifyingKey` over `<protected>.<payload>` (B8); a bad one is `400 malformed`, counted in `refused`.
- `newAccount`: `201`, `Location: <base>/acct/<n>`, body `{"status": "valid", "contact": […]}`; the JWK thumbprint (RFC 7638: SHA-256 of `{"crv":"P-256","kty":"EC","x":…,"y":…}`, base64url) is kept with the account.
- `newOrder` (payload `{"identifiers": [{"type": "dns", "value": …}]}`): `201`, `Location: <base>/order/<n>`, body `{status: "pending", identifiers, authorizations: [<base>/authz/<n>], finalize: <base>/finalize/<n>}`. The authorization (POST-as-GET, empty payload): `{status, identifier, challenges: [{type: "tls-alpn-01", url, token, status}, {type: "http-01", url, token, status}]}`; a token is 32 bytes of the OS as base64url.
- A challenge POST (payload `{}`): the validation runs before the answer (ruling 23), with a `tokio_rustls` client (roots: none; the leaf is checked by hand with `x509-parser`: self-signed, the only SAN is the name, the `1.3.6.1.5.5.7.1.31` extension critical with the DER `OCTET STRING` of SHA-256(`<token>.<thumbprint>`)) or a plain `GET` over a `TcpStream` (the body must equal `<token>.<thumbprint>`). A pass makes the challenge, the authorization and the order `valid`/`ready`; a fault makes them `invalid` with an `error` problem. The answer is the challenge JSON.
- `finalize` (payload `{"csr": <base64url DER>}`): the order must be `ready`; the CSR (`CertificateSigningRequestParams::from_der`, fact F8) must name exactly the identifier; the leaf is signed by the issuing CA with `not_before` = clock, `not_after` = clock + life, a serial of 16 bytes of the OS; the order becomes `valid` with `certificate: <base>/cert/<n>`. The certificate (POST-as-GET): `200`, `Content-Type: application/pem-certificate-chain`, the leaf then the issuing CA in PEM.
- `fail_next(step)` answers `500` with `{"type": "urn:ietf:params:acme:error:serverInternal", "detail": "a test fault"}` (for `Validation`: the challenge is `invalid`).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the client of the test is `instant-acme` with a test `HttpClient` that sends with `reqwest` and the directory root (a minimal one in the test file; Task 5 makes the product one).

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-tls/tests/test_acme.rs`:
  - **Fact B8:** `b8_es256_jws_verifies` (a JWS of `instant-acme` captured by the server verifies; one byte changed does not). Answer B8.
  - **A1 `an_order_with_tls_alpn_01`:** an account, an order for `a.example`, a TLS-ALPN-01 answer served by a `TlsListener` of Task 3 with the validation key put (`route("a.example", Some(addr), None)`), `set_ready`, `refresh` gives `ready`, `finalize_csr`, `certificate()` gives a chain whose leaf names `a.example`, verifies to `issuing_root()` (with `rustls-webpki`, dev-dependency), and has `not_after` = clock + 90 days. `validations("tls-alpn-01") == (1, 0)`, `issued().len() == 1`.
  - **A2 `a_wrong_answer_is_refused`:** the validation key of another token (a digest of other bytes): the challenge is `invalid`, the order is `invalid`, `validations == (0, 1)`, nothing is issued. Also: a listener that serves the real leaf for `acme-tls/1` (no challenge put, a resolver that returns its normal certificate) is refused.
  - **A3 `http_01`:** a tiny `axum` server on 127.0.0.1:0 that answers the key authorization: valid; one that answers another text: invalid.
  - **A4 `jws_rules`:** a nonce used two times, a `url` of another endpoint, an unknown `kid`: each `400`, `refused()` counts 3. The twin: a normal request after them passes.
  - **A5 `faults_and_life`:** `fail_next(Finalize, 1)`: the first finalize is `500`, the second passes. `set_life(10 days)`: the next leaf has that life. The clock moved by the test sets `not_before`.

- [ ] **Step 2: Add the server with wrong bodies** (each validation passes with no connection; `finalize` issues with `not_after` = 0), run `cargo test -p ferrobase-tls --features test-support --test test_acme` — Expected: FAIL on the assertions of A2, A1.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-tls --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-tls docs/plans/2026-12-14-services-1e-tls-facts.md
git commit -m "tls: a test ACME server that checks each challenge by a real connection"
```

### Task 5: The owned ACME client and one order **[Security]**

**Files:**
- Create: `crates/ferrobase-tls/src/acme_http.rs`, `crates/ferrobase-tls/src/acme.rs`, `crates/ferrobase-tls/src/store.rs`, `crates/ferrobase-tls/tests/acme.rs`
- Modify: `Cargo.toml` (`instant-acme = { version = "=0.8.6", default-features = false, features = ["ring"] }` with a comment that names part 1e-8 and ruling 2), `crates/ferrobase-tls/{Cargo.toml,src/lib.rs,src/error.rs}`

**Interfaces:**
- Consumes: Tasks 1, 3, 4; facts F4, B3, B4.
- Produces:

```rust
// crates/ferrobase-tls/src/acme_http.rs
/// The roots of the ACME client.
#[derive(Clone)]
pub enum Roots { System, /// Only these roots (feature `test-support` of the binary: `--test-acme-root`).
    Only(Vec<rustls_pki_types::CertificateDer<'static>>) }
/// The owned HTTP client of ACME (ruling 3).
pub struct OwnedClient { /* reqwest::Client, the clock */ }
impl OwnedClient {
    /// # Errors
    /// `TlsError::AcmeClient` when the client cannot be built.
    pub fn new(roots: &Roots, clock: std::sync::Arc<dyn ferrobase_data::Clock>) -> Result<OwnedClient, TlsError>;
}
impl instant_acme::HttpClient for OwnedClient { /* ruling 3; B4 */ }

// crates/ferrobase-tls/src/store.rs
/// One stored certificate, as the service sees it. `Debug` hides the key.
#[derive(Clone)]
pub struct CertRow { pub name: String, pub chain_pem: String, pub key_der: zeroize::Zeroizing<Vec<u8>>, pub not_after_ms: i64 }
/// Where the service keeps its state (the binary: the sealed tables of auth). Each method blocks: the service calls it
/// in `spawn_blocking`.
pub trait CertStore: Send + Sync + 'static {
    /// Each stored row that opens, and the names of the rows that do not open.
    fn load(&self) -> Result<(Vec<CertRow>, Vec<String>), TlsError>;
    /// Stores one row (insert or replace).
    fn save(&self, row: &CertRow) -> Result<(), TlsError>;
    /// The credentials JSON of the account of `directory`.
    fn account(&self, directory: &str) -> Result<Option<zeroize::Zeroizing<String>>, TlsError>;
    /// Stores the credentials JSON of the account of `directory`.
    fn save_account(&self, directory: &str, credentials: &str) -> Result<(), TlsError>;
}
/// A store in memory (tests and `test-support`).
#[derive(Default)]
pub struct MemoryStore { /* Mutex<BTreeMap<…>> */ }
impl CertStore for MemoryStore { /* … */ }
impl MemoryStore {
    /// The number of `save` calls (a test waits on the store through the service's watch, never by a poll of this).
    #[must_use]
    pub fn saves(&self) -> usize;
}

// crates/ferrobase-tls/src/acme.rs
/// The challenge kind (`tls.acme.challenge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeKind { TlsAlpn01, Http01 }
/// The answers of live HTTP-01 challenges: token → key authorization. The router of `tls.httpPort` reads it.
#[derive(Clone, Default)]
pub struct Challenges { /* Arc<Mutex<HashMap<String, String>>> */ }
impl Challenges {
    /// The key authorization of `token`, when its challenge is live.
    #[must_use]
    pub fn answer(&self, token: &str) -> Option<String>;
}
/// What an order needs.
pub struct AcmeConfig {
    pub directory: String,
    /// `tls.acme.email`; `Debug` hides it.
    pub email: Option<String>,
    pub challenge: ChallengeKind,
}
/// One order for `name` (ruling 14): the account (loaded or made and stored), the order, the challenge (a validation
/// certificate put in `resolver`, or an answer put in `challenges`, withdrawn at each end), the poll on `clock`
/// (ruling 4), a new P-256 key, the CSR, the finalize, the chain, and its checks. Gives the row to store (not stored
/// yet).
///
/// # Errors
/// `TlsError::{Acme(code), AcmeTimeout, AcmeInvalid, BadChain, KeyGen, Store}`.
pub async fn issue(
    name: &str,
    config: &AcmeConfig,
    client: &std::sync::Arc<OwnedClient>,
    store: &std::sync::Arc<dyn CertStore>,
    resolver: &crate::resolver::CertResolver,
    challenges: &Challenges,
    clock: &std::sync::Arc<dyn ferrobase_data::Clock>,
) -> Result<CertRow, TlsError>;

// crates/ferrobase-tls/src/error.rs (new variants, each with a fixed text and a code)
//   AcmeClient ("acme_client"), AcmeUrl ("acme_url"), AcmeTimeout ("acme_timeout"), AcmeConnect ("acme_connect"),
//   AcmeNetwork ("acme_network"), AcmeAnswer ("acme_answer"), AcmeStatus(u16) ("acme_status"),
//   Acme(&'static str) — a fixed word for an `instant_acme::Error` kind ("acme_problem", "acme_crypto", "acme_other");
//   AcmeInvalid ("acme_invalid": the order or a challenge became invalid), BadChain ("bad_chain"), Store ("store").
```

**Rules:**
- `OwnedClient::request(req)`: check `req.uri().scheme_str() == Some("https")` (else `AcmeUrl`); build a `reqwest::Request` with the method, the URI as text (never logged), the headers, and the body bytes (`http_body_util::BodyExt::collect` of the `BodyWrapper`); send it inside `before(clock, 30 s, …)` (a `tokio::select!` with `clock.sleep_until(now + 30 000)`: `AcmeTimeout`); read the body with the bounded read of 1 MiB (the model of `ferrobase-push/src/http.rs` `read_limited`; more is `AcmeAnswer`); build `BytesResponse` (B4) from the status, the headers and the bytes. A `reqwest` error maps to `AcmeTimeout`, `AcmeConnect` or `AcmeNetwork` by `is_timeout`/`is_connect`, never formatted; the `instant_acme::Error` that `request` returns is `Error::Other(Box::new(TlsError::…))` (B4).
- `issue`: `Account::builder_with_http(Box::new(ArcClient(client.clone())))` (a newtype that implements `HttpClient` by delegation); the account: `store.account(directory)` → `from_credentials(serde_json::from_str(…))`, else `create(&NewAccount { contact, terms_of_service_agreed: true, only_return_existing: false }, directory, None)` and `store.save_account(directory, serde_json::to_string(&credentials))` (B3) — each store call in `spawn_blocking`. Then `new_order(&NewOrder::new(&[Identifier::Dns(name)]))`; for each authorization that is `Pending`: the challenge of the kind; TLS-ALPN-01: a self-signed `rcgen` leaf with the one SAN `name` and `CustomExtension::new_acme_identifier(&digest)` where `digest: [u8; 32]` comes from `key_authorization().digest()` through `<[u8; 32]>::try_from` (else `Acme("acme_crypto")`), as a `CertifiedKey` put with `resolver.put_challenge(name, …)`; HTTP-01: `challenges.put(token, key_authorization.as_str())`; then `set_ready`. A guard value withdraws the challenge at each end of `issue` (also an error, also a drop of the future). The poll of ruling 4 on `refresh().status`: `Ready` goes on, `Invalid` is `AcmeInvalid`, `Pending`/`Processing` waits on the clock. Then `KeyPair::generate()` (`KeyGen`), `CertificateParams::new(vec![name])` and `serialize_request(&key)`, `finalize_csr(csr.der())`, then the poll of `certificate()` (`None` waits). The chain is checked (ruling 14: `parse_chain_and_key`, `covers(leaf, name)`, `not_after > clock.now_ms()`; else `BadChain`).
- `rcgen` and `serde_json` become normal dependencies of `ferrobase-tls` (no longer test-support only).
- No log line in `issue` holds a URL, a token, a key authorization or credentials; it logs `info` `acme_order_started` and `acme_order_done` with the name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a `TestClock`; the test ACME server of Task 4 with its directory root as `Roots::Only`; a `TlsListener` of Task 3 serves the resolver for the TLS-ALPN-01 checks.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-tls/tests/acme.rs`:
  - **O1 `issue_with_tls_alpn_01`:** `issue("a.example", …)` gives a row whose chain names `a.example` and whose key matches; the `MemoryStore` has one account; a second `issue` for `b.example` reuses it (`server.accounts() == 1`); after each `issue`, `resolver` has no live challenge (an `acme-tls/1` handshake fails).
  - **O2 `issue_with_http_01`:** the HTTP-01 answer is served by a test `axum` router that reads `Challenges::answer`; valid; after `issue`, `answer(token)` is `None`.
  - **O3 `a_failed_validation_is_invalid`:** `fail_next(Validation, 1)`: `Err(AcmeInvalid)`; the challenge is withdrawn; the twin: the next `issue` passes.
  - **O4 `the_poll_waits_on_the_clock`:** `server.stay_processing(1)` makes the order answer `processing` for one read: `issue` waits until the test advances the `TestClock` by 1 s, then ends. The test proves the wait: before the advance, the future is still pending after the server has counted the read that answered `processing` (the test awaits `server.requests()` up to that count). Also: without an advance past 10 minutes of the clock, an order that stays `processing` gives `AcmeTimeout` after the test advances the clock by 10 minutes.
  - **O5 `the_client_rules`:** an `http://` directory URL is `AcmeUrl` with no request sent; a server that answers a body of 2 MiB is `AcmeAnswer`; a server that redirects (`302` to the test server) is not followed (the error is `AcmeStatus(302)` or `Acme(…)`, and the target counts no request); a client built with `Roots::Only` of another CA fails with `AcmeNetwork`/`AcmeConnect` (no request reaches the handler). The `Display` and `Debug` of each error hold no URL, port or token (a marker search for `127.0.0.1` and the token text).
  - **O6 `a_bad_chain_is_refused`:** `server.misissue_next()`: `BadChain`; nothing is returned to store.

- [ ] **Step 2: Add the names with wrong bodies** (`issue` gives `Err(AcmeInvalid)`; `request` gives `AcmeNetwork`), run `cargo test -p ferrobase-tls --features test-support --test acme` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-tls --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks (O5: https only, no redirect, a bounded body, roots; O1–O3: the challenge is withdrawn at each end; O6: a chain is checked before it is used; no secret in an error):

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-tls
git commit -m "tls: the owned ACME client and one order, polled on the clock"
```

### Task 6: The `Tls` service: renewal, certificates for listeners, the files mode

**Files:**
- Create: `crates/ferrobase-tls/src/service.rs`, `crates/ferrobase-tls/tests/service.rs`, `crates/ferrobase-tls/tests/files_mode.rs`
- Modify: `crates/ferrobase-tls/src/{lib.rs,resolver.rs,error.rs}`

**Interfaces:**
- Consumes: Tasks 1, 3, 5.
- Produces:

```rust
// crates/ferrobase-tls/src/service.rs
/// The source of the two files of the files mode: the binary reads them with the checks of ruling 19. Gives the bytes
/// of the chain and of the key.
pub type FileSource = Box<dyn Fn() -> Result<(zeroize::Zeroizing<Vec<u8>>, zeroize::Zeroizing<Vec<u8>>), TlsError> + Send + Sync>;
/// The mode of the service.
pub enum Mode {
    /// ACME (ruling 16).
    Acme { config: crate::acme::AcmeConfig, client: std::sync::Arc<crate::acme_http::OwnedClient>, store: std::sync::Arc<dyn crate::store::CertStore> },
    /// Files (ruling 19).
    Files { source: FileSource },
}
/// What the service needs.
pub struct TlsConfig {
    /// `tls.domains`, in lower case, the first is the default.
    pub domains: Vec<String>,
    pub mode: Mode,
    pub clock: std::sync::Arc<dyn ferrobase_data::Clock>,
}
/// The renewal back-off (ruling 16): 5 min, doubled, at most 6 h.
pub const BACKOFF_FIRST_MS: i64 = 5 * 60 * 1000;
pub const BACKOFF_MAX_MS: i64 = 6 * 60 * 60 * 1000;
/// The files check (ruling 19).
pub const FILES_CHECK_MS: i64 = 5 * 60 * 1000;
/// The TLS service.
pub struct Tls { /* resolver, challenges, domains, a stop flag, the tasks */ }
impl Tls {
    /// Starts the service. Files mode: the first read and checks happen here (a fault is the error of the start). ACME
    /// mode: the stored rows are loaded and served (in `spawn_blocking`), and one task orders and renews each name.
    ///
    /// # Errors
    /// Files: the error of the source or of the checks (`Chain`, `Key`, `KeyMismatch`, `NotNamed(domain)`, `Ended`).
    /// ACME: `Store`.
    pub async fn start(config: TlsConfig) -> Result<(std::sync::Arc<Tls>, TlsGuard), TlsError>;
    /// The resolver of the listener.
    #[must_use]
    pub fn resolver(&self) -> crate::resolver::CertResolver;
    /// The HTTP-01 answers (the router of `tls.httpPort`).
    #[must_use]
    pub fn challenges(&self) -> crate::acme::Challenges;
    /// The certificate of `name` for a listener of another part (ruling 18). Waits for the first certificate.
    ///
    /// # Errors
    /// `NotManaged` for a name that `tls.domains` does not list; `Stopped` when the service ends first.
    pub async fn certificate(&self, name: &str) -> Result<tokio::sync::watch::Receiver<std::sync::Arc<rustls::sign::CertifiedKey>>, TlsError>;
    /// Reads the files again now (SIGHUP; files mode). Does nothing in ACME mode.
    pub fn reload(&self);
    /// A watch of the count of renewal tasks that sleep until their next time (feature `test-support`; R3 waits on it).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn renewals_waiting(&self) -> tokio::sync::watch::Receiver<usize>;
    /// A watch of the count of failed orders (feature `test-support`; R4 and R5 wait on it).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn failures(&self) -> tokio::sync::watch::Receiver<u64>;
}
/// Ends the tasks of the service (ruling 21). Dropped: the tasks are aborted.
pub struct TlsGuard { /* … */ }
impl TlsGuard {
    /// Stops the tasks and waits for them.
    pub async fn end(self);
}

// error.rs (new variants): NotManaged ("not_managed"), Stopped ("stopped").
```

**Rules:**
- ACME mode: `start` loads the rows (`store.load()` in `spawn_blocking`); a row whose name is a managed domain and that parses (`parse_chain_and_key`) and `covers` its name is served (`resolver.set`); a row of a name that is not managed stays in the table and is not served. For each domain, a task: `loop { let due = current.map_or(now, |c| renew_at(c.not_before_ms, c.not_after_ms)); clock.sleep_until(due) (with the stop); take the order mutex (ruling 17); issue(); on Ok: store.save in spawn_blocking (a store failure is an error of the try: the new certificate is not served, so that a restart serves what is stored), resolver.set, info tls_renewed, backoff = BACKOFF_FIRST_MS; on Err(e): tracing::error!(event = "tls_renewal_failed", code = e.code(), "a TLS certificate was not renewed; the old one stays"), sleep_until(now + backoff), backoff = min(2 × backoff, BACKOFF_MAX_MS) }`. The first order of a name with no row runs at once.
- `certificate(name)`: lower-case `name`; not in the domains: `NotManaged`. Else a `watch::Receiver<Option<Certified>>` of the resolver is mapped by a small task into a new `watch::channel` of `Arc<CertifiedKey>` that is made when the first `Some` comes (the future waits for it with the stop); the task forwards each later `Some` and ends with the service.
- Files mode: `start` calls the source, `key_from_pem`, `parse_chain_and_key`, `covers` for each domain (`NotNamed(domain)`), `not_after > now` (`Ended`), then `CertResolver::single`. A task wakes every `FILES_CHECK_MS` on the clock or at `reload()` (a `tokio::sync::Notify`), calls the source, and when the bytes differ from the kept bytes (compared with `subtle::ConstantTimeEq` is not needed: a plain compare of two buffers that this process holds) runs the same checks; a pass calls `set_all` and logs `info` `tls_files_reloaded`; a fault keeps the old certificate and logs `tracing::error!(event = "tls_files_reload_failed", code = e.code(), …)`. At each check, a certificate with `now >= renew_at(…)` logs one `warn` `tls_files_cert_ends_soon`.
- `TlsGuard::end` sets the stop flag, notifies, and joins each task (an order in progress is dropped: the challenge guard of Task 5 withdraws it).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the `TestClock` moves the renewal, the back-off and the files check; a test waits on a watch (`certificate(name)`, `issued_count()`), a log line or a count, never on time.

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase-tls/tests/service.rs` (an `AcmeServer`, a `MemoryStore`, a `TlsListener` on the resolver for the validations, `route` of each name to it):
    - **R1 `the_first_start_orders_each_name`:** domains `a.example`, `b.example`: `certificate("a.example")` and `("b.example")` resolve; the store has two rows; `issued().len() == 2`. `certificate("c.example")` is `NotManaged`.
    - **R2 `a_restart_serves_the_stored_rows`:** a second `Tls::start` over the same store and clock: `certificate("a.example")` resolves with the stored leaf (the same serial) and `issued().len()` stays 2.
    - **R3 `renewal_at_a_third_of_the_life`:** life 90 days: advance the clock by 59 days: no new order (the test waits until `renewals_waiting()` reads 2 again after the advance, then `issued().len()` is still 2); advance by 1 more day: the receiver of `certificate("a.example")` gets a new key (a new serial); the store has the new row.
    - **R4 `a_failed_renewal_keeps_the_old_certificate`:** at the renewal time with `fail_next(Finalize, 1)`: one `error` line `tls_renewal_failed` with `code` (captured with the marker of the test's thread: the service runs on the test's current-thread runtime), the receiver still holds the old key, a handshake still gets the old serial; advance by 5 minutes: the renewal succeeds and the receiver gets the new key. The line has no field but `event` and `code` (the captured fields).
    - **R5 `the_backoff_doubles`:** `fail_next(Finalize, 3)`: the tries happen at +0, +5 min, +10 min after the previous try (the test waits for `failures()` to reach 1, 2, 3; after each it advances the clock by one minute less than the back-off and checks that `failures()` did not change once `renewals_waiting()` reads the full count again, then advances the last minute), then a success at +20 min.
    - **R6 `the_stop_ends_the_tasks`:** `TlsGuard::end` during a held order (`server.hold(Step::Validation)`, awaited with `reached()`): `end` returns, `certificate(...)` of a waiting caller gives `Stopped`, and the challenge is withdrawn.
  - `crates/ferrobase-tls/tests/files_mode.rs` (a source closure over two `Mutex<Vec<u8>>` of the test):
    - **F1 `files_serve_one_certificate`:** a chain that covers `a.example` and `*.b.example` with domains `a.example`, `x.b.example`: start passes and serves it for both and for no SNI.
    - **F2 `files_refuse_at_start`:** a chain that does not cover `c.example` (`NotNamed("c.example")`), a key of another chain (`KeyMismatch`), an ended chain (`Ended`), a source error (passed through).
    - **F3 `files_reload`:** change the bytes to a new valid pair, advance the clock by 5 minutes: the next handshake gets the new leaf, one `info` `tls_files_reloaded`; change to a bad pair and call `reload()`: the old leaf stays, one `error` `tls_files_reload_failed`; the same bytes again at the next check: no line (no change).
    - **F4 `files_warn_near_the_end`:** a pair whose `renew_at` is past: one `warn` `tls_files_cert_ends_soon` at each check.

- [ ] **Step 2: Add the names with wrong bodies** (`start` serves nothing and starts no task; `certificate` gives `Stopped`), run `cargo test -p ferrobase-tls --features test-support --test service --test files_mode` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-tls --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase-tls
git commit -m "tls: the service that orders, renews and reloads certificates on the clock"
```

### Task 7: The keys `tls.*`, the checked file read, and the routers of TLS **[Security]**

**Files:**
- Create: `crates/ferrobase/src/tls_settings.rs`, `crates/ferrobase/src/tls_http.rs`, `crates/ferrobase/tests/tls_keys.rs`
- Modify: `crates/ferrobase-config/src/{file.rs,lib.rs}`, `crates/ferrobase-config/tests/file.rs` (or the test file of `config_file_rules`), `crates/ferrobase/src/{serve_settings.rs,config_command.rs,lib.rs,main.rs}`, `crates/ferrobase/Cargo.toml` (`ferrobase-tls`), `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}`

**Interfaces:**
- Consumes: Task 6 (`ChallengeKind`, `Challenges`), facts F10, F11, F19.
- Produces:

```rust
// crates/ferrobase-config/src/file.rs
/// The checks of a file of the operator beside the link, FIFO and type checks (ruling 20).
#[derive(Debug, Clone, Copy)]
pub struct FileRule {
    /// The most bytes.
    pub max_bytes: u64,
    /// True for a key: no bit for the group or others. False: no write bit for the group or others.
    pub private: bool,
}
/// Reads `path` with the checks of the configuration file and `rule`. Messages say "the <what> <path> …".
///
/// # Errors
/// `ConfigError` with the path as given and the rule.
pub fn read_checked_file(path: &std::path::Path, what: &str, rule: FileRule) -> Result<zeroize::Zeroizing<Vec<u8>>, ConfigError>;

// crates/ferrobase/src/tls_settings.rs
/// The mode (`tls.mode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsModeSetting { Off, Acme { directory: String, email: Option<String>, challenge: ferrobase_tls::acme::ChallengeKind, http_port: u16 }, Files { cert: std::path::PathBuf, key: std::path::PathBuf } }
/// The settings of TLS (ruling 6). `Debug` hides the email.
#[derive(Clone, PartialEq, Eq)]
pub struct TlsSettings {
    pub mode: TlsModeSetting,
    pub port: u16,
    pub bind: Vec<std::net::IpAddr>,
    /// True when `bind` is the default (ruling 7).
    pub default_bind: bool,
    pub domains: Vec<String>,
    /// A `tls.*` key is set while the mode is off.
    pub keys_unused: bool,
}
impl Default for TlsSettings { /* Off, 443, [0.0.0.0, ::], true, [], false */ }
impl TlsSettings {
    /// The ten keys (ruling 6).
    pub const KEYS: &'static [ferrobase_config::KeySpec];
    /// Resolves the keys; `public_url` is `http.publicUrl` (ruling 8).
    ///
    /// # Errors
    /// A bad value: the key, its source and the rule.
    pub fn resolve(layers: &ferrobase_config::Layers, registry: &ferrobase_config::Registry, public_url: &url::Url) -> anyhow::Result<TlsSettings>;
    /// True when `tls.mode` is not `off`.
    #[must_use]
    pub fn on(&self) -> bool;
}
/// The two files of the files mode, read with the checks of ruling 19.
pub fn file_source(cert: std::path::PathBuf, key: std::path::PathBuf) -> ferrobase_tls::service::FileSource;

// crates/ferrobase/src/tls_http.rs
/// The HSTS value (spec 11.2).
pub const HSTS: &str = "max-age=31536000";
/// Adds `Strict-Transport-Security` to each answer that has none.
pub fn hsts_layer(router: axum::Router) -> axum::Router;
/// The router of the TLS listener: `app` with the `TlsTransport` marker on each request and HSTS on each answer (ruling 10).
pub fn tls_router(app: axum::Router) -> axum::Router;
/// The router of `tls.httpPort` (ruling 11).
pub fn http01_router(challenges: ferrobase_tls::acme::Challenges, plain_http: ferrobase_auth::http::PlainHttpPeers, domains: Vec<String>, tls_port: u16) -> axum::Router;
```

**Rules:**
- `read_checked_file` is the body of `read_checked` (fact F19) with `what` in each message, `rule.max_bytes` in place of `MAX_CONFIG_BYTES`, and for `rule.private` the check `mode & 0o077 != 0` → "the <what> <path> has mode <mode>; the group and others must have no access". `ConfigFile::read` calls it with `"configuration file"` and `FileRule { max_bytes: MAX_CONFIG_BYTES, private: false }`: each existing message stays the same.
- `TlsSettings::KEYS`: `tls.mode`, `tls.port`, `tls.bind` (repeat), `tls.domains` (repeat), `tls.acme.directory`, `tls.acme.email`, `tls.acme.challenge`, `tls.httpPort`, `tls.certFile`, `tls.keyFile`, each `Place::Deployment`. `resolve` follows `BackupSettings::resolve` (fact F19): `scalar`/`whole` for the values, the rules of ruling 6, the public URL rule of ruling 8 (with `tls.mode` on: `https`, a host in `tls.domains`; `acme` and an IP host is refused), `tls.certFile`/`tls.keyFile` absolute and required with `files` (refused with `acme`), `tls.httpPort` must differ from `tls.port` with `http-01` (a refusal names both keys). A message never holds the value of `tls.acme.email`.
- `serve_settings::registry_with` chains `TlsSettings::KEYS`; `dev_registry` ignores their env names. `Settings` gets `pub tls: tls_settings::TlsSettings` (`dev` and `test-server` keep the default `Off`); `main.rs` resolves it beside the others (fact F19, `main.rs` near the `BackupSettings::resolve` line). `config_command.rs`: `Defaults` gets `tls`, and `default_of` an arm for each key (the defaults of ruling 6; `tls.domains` derived from the public URL; `tls.acme.email`, `tls.certFile`, `tls.keyFile` `null`).
- `tls_router`: `app.layer(axum::middleware::map_request(|mut request: Request| async move { request.extensions_mut().insert(TlsTransport); request }))` then `hsts_layer`. `hsts_layer`: `axum::middleware::map_response` that inserts the header when it is not there.
- `http01_router`: one `fallback` handler with `ConnectInfo<SocketAddr>`, `Method`, `Uri`, `HeaderMap` that follows ruling 11 exactly: (a) `GET` and a path `/.well-known/acme-challenge/<token>` with `<token>` of `[A-Za-z0-9_-]{1,128}` → `200 text/plain` with the answer, else `404`; (b) a session (`AUTHORIZATION` present, or the path is `/api/auth` or starts with `/api/auth/`, or the path is `/ws`) and `!plain_http.allows(peer.ip(), false, headers.contains_key(ORIGIN))` → `routes_http::refuse(403, "insecure_transport", INSECURE_TRANSPORT)`; (c) else `308` with `Location` of ruling 11 (the `Host` header parsed as `<name>[:port]`, the name lower-cased and kept only when it is in `domains`; the path and query as given, starting with `/`; a request target that does not start with `/` uses `/`) and an empty body; then `hsts_layer`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each config or key file of a test has mode 0600 (or the mode under test) set by the test; peers come from an inserted `ConnectInfo` (the routers) or from a child process (Task 8).

- [ ] **Step 1: Write the failing tests.**
  - In the test file of `config_file_rules` of `ferrobase-config`: **G1 `a_checked_file_with_a_rule`:** `read_checked_file(path, "TLS key file", FileRule { max_bytes: 100, private: true })` refuses a file of mode 0640 ("the group and others must have no access"), 0604, a file of 101 bytes, a link to a link, a FIFO, a directory; reads a file of 0600. With `private: false`: 0644 passes, 0664 is refused. The existing tests of the configuration file pass unchanged.
  - `crates/ferrobase/tests/tls_keys.rs` (the model of `backup_keys.rs`):
    - **G2 `the_defaults`:** no key: `Off`, port 443, bind `[0.0.0.0, ::]` with `default_bind`, domains `[host of the public URL]`.
    - **G3 `each_rule`:** `tls.mode = acme` with an `http://` public URL; a public host not in `tls.domains`; an IP public host with `acme` (and the twin with `files`: passes); a domain with `*`, with `_`, of one label, of 254 bytes; `tls.acme.directory = "http://x"`; `tls.acme.email` with a space (the message does not hold the email text: a marker); `files` with no `tls.keyFile`; a relative `tls.certFile`; `acme` with `tls.certFile` set; `http-01` with `tls.httpPort = tls.port`; `tls.bind = "a"`. Each stops with the key and its source. The twins: `staging`, an `https` URL, two domains, `files` with two absolute paths.
    - **G4 `env_names_and_unused`:** `FERROBASE_TLS_MODE=acme` from the env is read; `FERROBASE_TLS_PORTS` (a typo) stops the start; `tls.port = 8443` with `tls.mode = off` sets `keys_unused`.
  - `crates/ferrobase/src/tls_http.rs` unit tests (`#[cfg(test)]`, `tower::ServiceExt::oneshot`):
    - **H1 `port_80_refuses_a_session_from_an_outside_peer`:** from `192.0.2.9`: `GET /api/app/x` with `Authorization: Bearer x`, `POST /api/auth/sign-in`, `GET /api/auth`, `GET /ws` (upgrade headers): each `403` with `error.code == "insecure_transport"` and no `Location`. The twins: from `127.0.0.1` and from `10.1.2.3` with the trusted range `10.0.0.0/8`: `308`.
    - **H2 `port_80_redirects_the_rest`:** from `192.0.2.9`, `GET /a/b?c=d` with `Host: a.example`: `308`, `Location: https://a.example/a/b?c=d` (port 443); with `tls_port = 8443`: `https://a.example:8443/a/b?c=d`; `Host: evil.example`: `https://a.example/…` (the first domain); `Host: B.Example:80` with domains `[a.example, b.example]`: `https://b.example/…`. Each answer has `Strict-Transport-Security: max-age=31536000`.
    - **H3 `port_80_answers_the_challenge`:** a live token: `200` with the key authorization from `192.0.2.9`; an unknown token: `404`; a token with `/` or `.`: `404`; a `POST` to the challenge path: not the answer (redirect).
    - **H4 `the_tls_router_marks_and_adds_hsts`:** `tls_router` over a router whose handler answers whether `TlsTransport` is in the extensions: `true`, and the answer has HSTS; a handler that sets its own HSTS keeps its value.
  - Update `crates/ferrobase/tests/serve_settings.rs` (`s3`: `+ 10` keys, the `tls.` count 10, the secret keys unchanged) and `crates/ferrobase/tests/config_cli.rs` (`x1`: the line count + 10, and `tls.port = 443  # the default`).

- [ ] **Step 2: Add the names with wrong bodies** (`resolve` gives the default; `http01_router` redirects each request; `tls_router` adds nothing; `read_checked_file` ignores `rule`), run `cargo test -p ferrobase-config --features test-support` and `cargo test -p ferrobase --features test-support --test tls_keys --test serve_settings --test config_cli --lib tls_http` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** the commands of step 2 — Expected: PASS. Known-breakable: `ferrobase-config/tests/*` (the messages of the configuration file), `serve_settings.rs`, `config_cli.rs`, `config_secret_cli.rs`, `dev_command.rs` (the env names that `dev` ignores). Then the last commands.

- [ ] **Step 5: Commit** with the security checks (H1: no redirect of a session from an outside peer; H2: no open redirect; G1: a private key file; G3: no email in a message):

```bash
git add crates/ferrobase-config crates/ferrobase
git commit -m "ferrobase: the keys tls.*, the checked read of a key file, and the routers of TLS and port 80"
```

### Task 8: The TLS listeners of `serve` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/tls_service.rs`, `crates/ferrobase/tests/tls_serve.rs`, `crates/ferrobase/tests/common/tls.rs`
- Modify: `crates/ferrobase/src/{lib.rs,main.rs}` (the start, the ready line, the stop, SIGHUP, the hidden flag `--test-acme-root`), `crates/ferrobase/Cargo.toml` (dev-dependency `ferrobase-tls` with `test-support`), the facts file (B9)

**Interfaces:**
- Consumes: Tasks 2, 3, 5, 6, 7; facts F10 to F13, B9.
- Produces:

```rust
// crates/ferrobase/src/tls_service.rs
/// The `CertStore` of `serve`: the sealed tables of auth (Task 2). Holds the auth service weakly, as the pool does.
pub struct AuthCertStore { /* Weak<Auth> */ }
impl AuthCertStore { #[must_use] pub fn of(auth: &std::sync::Arc<ferrobase_auth::service::Auth>) -> AuthCertStore; }
impl ferrobase_tls::store::CertStore for AuthCertStore { /* load_certs, save_cert, load_account, save_account; an auth error is TlsError::Store, its text not kept */ }
/// What `start` gives when TLS is on.
pub struct TlsStarted {
    pub tls: std::sync::Arc<ferrobase_tls::service::Tls>,
    pub guard: ferrobase_tls::service::TlsGuard,
    pub listener: ferrobase_tls::listener::TlsListener,
    pub tls_port: u16,
    /// The listener of `tls.httpPort` (HTTP-01 only), and its port.
    pub http01: Option<(Vec<tokio::net::TcpListener>, u16)>,
}
/// Starts the service and binds the listeners (rulings 7, 9, 11). Called in `start` after the auth service opened and
/// before the ready line.
///
/// # Errors
/// A bind failure, the files checks, the store.
pub async fn start_tls(settings: &crate::tls_settings::TlsSettings, auth: &std::sync::Arc<ferrobase_auth::service::Auth>, clock: std::sync::Arc<dyn ferrobase_data::Clock>, roots: ferrobase_tls::acme_http::Roots) -> anyhow::Result<Option<TlsStarted>>;
```

**Rules:**
- `start` (fact F10): after the loopback listener is bound, `start_tls(&settings.tls, &auth, clock, roots)` where `clock` is the clock of the files (system, or the harness clock) and `roots` is `Roots::System`, or with `test-support` and `--test-acme-root <path>` the PEM roots of that file. `Started` gets `tls: Option<TlsStarted>`. A failure stops the start (before the ready line) with the message of the error.
- `serve_until`: when `tls` is on, the app router is built once (`http::app_router(…)`) and cloned: the loopback listener gets `hsts_layer(app.clone())`, the TLS listener gets `tls_router(app)`, and each is served with `into_make_service_with_connect_info::<SocketAddr>()` (the TLS one through `tap_io(listener, keep_socket)`, Task 3). The HTTP-01 listeners each get `http01_router(tls.challenges(), plain_http.clone(), settings.tls.domains.clone(), tls_port)` through `ferrobase_sync::server::listener` (the head guard; HTTP/1.1 only after 1e-7). The served futures join the existing `select!`: the end of any of them ends the server as the loopback one does today. The ready line gets `"tls": {"port": tls_port, "httpPort": <port or null>}` (ruling 22). SIGHUP also calls `tls.reload()`. The stop (fact F12): `TlsGuard::end().await` right after the backup end and before `trim.end()`; the `Tls` is dropped with the other drops before the database closes.
- With `tls.mode` off nothing changes (no layer, no listener, no ready member).
- `crates/ferrobase/tests/common/tls.rs`: `host_address() -> IpAddr` (fact B9: a UDP socket bound to `0.0.0.0:0`, `connect("192.0.2.1:9")`, `local_addr().ip()`; a loopback or unspecified answer panics with "this test needs an address of the host that is not loopback (ruling 26)"); `test_ca()` and `files(dir, names) -> (cert_path, key_path)` (a chain from an `rcgen` CA of the test, written 0600); `https_client(root, name, addr) -> reqwest::Client` (`.no_proxy()`, `.http1_only()`, `.tls_certs_only([root])`, `.resolve(name, addr)`, `redirect(Policy::none())`); `serve_tls(app, data, toml) -> (Server, ready line)` (the model of `serve_command` with a `ferrobase.toml` of mode 0600 in the data directory).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a child `serve` is waited on by its ready line, its answers and its exit; the test ACME server runs in the test process and is reached by the child through `tls.acme.directory` and `--test-acme-root`; `HANG_GUARD` on failure paths only.

- [ ] **Step 1: Answer B9** with a test `b9_the_host_has_an_outside_address` in `tls_serve.rs` that calls `host_address()`.

- [ ] **Step 2: Write the failing tests** `crates/ferrobase/tests/tls_serve.rs` (feature `test-support`):
  - **V1 `a_peer_that_is_not_loopback_reaches_serve_over_tls`:** files mode (`tls.mode = "files"`, `tls.port = 0`, `tls.bind = ["<host address>"]`, `tls.domains = ["a.test"]`, public URL `https://a.test`): from the host address (a client whose peer is that address: `reqwest` with `.local_address(host_address())`), `GET https://a.test:<tls port>/api/auth/providers` (a public `GET` of `/api/auth`, refused over plain HTTP to an outside peer by PR #39) is `200`, has `Strict-Transport-Security: max-age=31536000`, and the server's HTTP version is HTTP/1.1. The twin: with `tls.mode = off`, the same deployment answers no connection on the host address (the bind is loopback only: a connect to `<host address>:<http.port>` is refused).
  - **V2 `port_80_from_an_outside_peer`:** ACME mode with `http-01` against an `AcmeServer` (`tls.acme.directory = <server URL>`, `--test-acme-root <file of directory_root_pem>`, `tls.httpPort = 0`, `tls.bind = ["<host address>"]`, the test routes `a.test` to `(None, Some(<host>:<httpPort>))` after the ready line): the certificate is issued (`issued_count` reaches 1) and `GET https://a.test:<tls port>/` answers over TLS with the issued leaf (its serial equals `issued()[0].serial`); from the host address over plain HTTP to `<httpPort>`: `GET /api/auth/providers` is `403 insecure_transport` with no `Location`, `GET /` is `308` to `https://a.test:<tls port>/`; the challenge path of a token that is not live is `404`.
  - **V3 `tls_alpn_01_through_serve`:** ACME mode with `tls-alpn-01` (`tls.bind = ["127.0.0.1"]`, the route of `a.test` to the TLS port): issued, served; a restart of the same data directory serves the stored certificate (the same serial) with no new order (`issued().len()` stays 1). The `_tls_certs` row exists and its `key` column is not the PKCS #8 of the served key (sealed): the test reads the row with a read-only connection after the stop.
  - **V4 `the_tls_listener_cuts_http2_and_slow_heads`:** files mode: a client with ALPN `[h2]` only fails the handshake; an `https` client with `http2_prior_knowledge()` (no ALPN, after 1e-7) gets no answer (an error); the twin `http1_only()` gets 200.
  - **V5 `files_mode_refuses_bad_files_at_start`:** a key file of mode 0640: the start fails with the path and "the group and others must have no access" on stderr, and no ready line; a certificate of `b.test` for the domain `a.test`: the start fails with `does not name a.test`. The twin: 0600 and the right name start.
  - **V6 `files_mode_reloads_at_sighup`:** after the start, the test writes a new pair (a new serial) and sends SIGHUP; the test waits for the stderr line `tls_files_reloaded`, then a new handshake gets the new serial.
  - **V7 `tls_off_changes_nothing`:** the ready line has no `tls` member and an answer of the loopback listener has no HSTS.

- [ ] **Step 3: Add the wiring with a wrong body** (`start_tls` returns `Ok(None)`), run `cargo test -p ferrobase --features test-support --test tls_serve` — Expected: FAIL on the assertions (no `tls` member, no answer on the host address).

- [ ] **Step 4: Implement** by the rules.

- [ ] **Step 5: Run** `cargo test -p ferrobase --features test-support --test tls_serve --test serve --test serve_plain_http --test serve_settings --test config_cli` and `cargo test -p ferrobase --features test-support --lib` — Expected: PASS. Known-breakable: `serve.rs` (the ready line and the stop), `serve_plain_http.rs` (the loopback listener), `mail_serve.rs` and `push_serve.rs` (the start order). Then the last commands.

- [ ] **Step 6: Commit** with the security checks (V1: the marker passes an outside TLS peer, and with TLS off nothing binds outside loopback; V2: port 80 refuses a session and redirects the rest; V3: the key is sealed; V4: HTTP/1.1 only after the handshake; V5: key file permissions):

```bash
git add crates/ferrobase docs/plans/2026-12-14-services-1e-tls-facts.md
git commit -m "ferrobase: serve listens on TLS with ACME or files, and port 80 for HTTP-01"
```

### Task 9: The documents and the full suites

**Files:**
- Modify: `README.md` (a new section `## TLS` after `## Backups`: the modes; the keys with an example `ferrobase.toml` for `acme` (TLS-ALPN-01 and HTTP-01) and for `files`; the agreement to the terms of the ACME service (ruling 15; the terms of Let's Encrypt); `tls.bind` and `CAP_NET_BIND_SERVICE` for ports below 1024 (for example `setcap cap_net_bind_service=+ep <binary>`, or a systemd `AmbientCapabilities=CAP_NET_BIND_SERVICE`); the public URL rule; what port 80 does (ruling 11); HSTS; the renewal at a third of the life, the back-off and Sentry; the files mode permissions and reload (5 minutes or SIGHUP); the sealed storage, the master key, `reset-secrets` and a restore with another key (a new certificate; the rate limits of Let's Encrypt); the Let's Encrypt staging checklist of "For the owner" item 11; a reverse proxy in front instead of `tls.mode`), `crates/ferrobase/tests/readme.rs` (`the_readme_has_a_tls_section`: each key of `TlsSettings::KEYS`, `staging`, `CAP_NET_BIND_SERVICE`, `insecure_transport`, `Strict-Transport-Security`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-8 built, with this plan and its facts; a section "11.3 Changes made during the build" that lists, one line each, rulings 2 to 27 where they changed or settled the text of 11.2 and section 14 (`instant-acme` with `ring` only; the key `tls.bind`; `KEYED_TABLES`; the reconciliation of port 80; `certificate(name)` for listed names; the polling on the clock), and the lines that the implementers of Tasks 1 to 8 report as "the build changed this"; section 14: the `instant-acme` line corrected), `docs/specs/2026-11-30-ferrobase-design.md` (the 1e row of section 12: "1e-1 to 1e-8 built", with this plan)

**Interfaces:**
- Consumes: each task.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README text and the spec changes. Run again — Expected: PASS.

- [ ] **Step 2: The full suites, one time (the controller, on the Linux machine).** `cargo test --workspace` and `cargo test --workspace --features <the test-support list of fact B1>,ferrobase-tls/test-support`, `pnpm --dir client test`, `pnpm --dir client typecheck`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. The controller writes the answers of B7 and B9 for the Linux machine. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 3: Commit:**

```bash
git add README.md crates docs
git commit -m "docs: the TLS of part 1e-8"
```

## After the last task

Report to the owner: what is proved (the tests of each task), the items of "For the owner", and what is not proved: an order against the real Let's Encrypt (staging is the owner's checklist), a validation from the internet (the tests validate from the same host), a renewal of a real certificate (the tests use the test clock and the test CA), a bind of port 443 or 80 with `CAP_NET_BIND_SERVICE`, a flood of slow handshakes larger than the queue (ruling 9), and the dev TLS listener with no head limit after its handshake (ruling 25).

## Open risks

1. **The merge order.** Ruling 5 needs 1e-7 in main before Task 1. If 1e-7 changes `HeadTimeoutIo`, the counts of the settings tests or the `p256` line again before it merges, Task 1 records the new facts and the tasks that change.
2. **The API of `instant-acme` 0.8.6** was read on docs.rs, not in the vendored source (facts B3, B4). A trait or type behind `hyper-rustls` stops Task 1 (ruling 2).
3. **The test of an outside peer (V1, V2)** needs an address of the host that is not loopback and a default route (fact B9). A CI runner with no such address fails the test; the test is never skipped.
4. **Dual stack** (fact B7): the bind of `0.0.0.0` and `::` with `IPV6_V6ONLY` is checked on macOS and on the Linux build machine only.
5. **Handshake flood.** At most 256 handshakes wait, each for 10 s; a client that opens 256 silent connections each 10 s holds the listener. The plain listener has no such bound either; a real fix is a limit for each peer (not in this plan).
6. **Renewal back-off.** A failure at the renewal time with a back-off of up to 6 h leaves about 30 days of tries for a 90-day certificate; a certificate of a shorter life (6 days, an ACME profile) has fewer tries.

## Self-review record

- Spec coverage (section 11.2): the keys `tls.mode`, `tls.port`, `tls.domains`, `tls.acme.directory` (with `staging`), `tls.acme.email`, `tls.acme.challenge` (with `tls.httpPort` and the redirect), `tls.certFile`, `tls.keyFile` (Task 7: G2, G3, G4; Task 8: V2); `instant-acme`, `rcgen` (key and CSR), `rustls` with a resolver that serves the current certificate and the TLS-ALPN-01 answer (Task 3: L1, L2; Task 5: O1); the tables `_tls_certs` and `_acme_accounts`, private, sealed with `ferrobase/1/wrap/tls`, in `WRAPPED` (Task 2: S1 to S7); renewal at a third of the life, the old certificate kept on failure, retries with back-off, Sentry (Task 6: R3, R4, R5); `Tls::certificate(name) -> watch::Receiver<Arc<CertifiedKey>>` (Task 6: R1, R6); HSTS (Task 7: H2, H4; Task 8: V1); the `TlsTransport` marker on each request of the TLS listener (Task 7: H4; Task 8: V1); port 80 refuses a session from an outside peer with 403, never a redirect (Task 7: H1; Task 8: V2); the test ACME server with a CA of `rcgen` that checks TLS-ALPN-01 by a real connection (Task 4: A1, A2); renewal on the test clock and a failed renewal that keeps the old certificate (Task 6: R3, R4); Let's Encrypt staging as an owner checklist (For the owner, item 11; Task 9).
- The brief: HTTP/1.1 only with ALPN `http/1.1` and `acme-tls/1` (Task 3: L2; Task 8: V4); the head guard after the handshake (Task 3: L3); a bind key and the first test from an outside peer (rulings 6, 7, 26; Task 8: V1, V2); the stored formats and the label (ruling 13); the files mode with permission checks and a reload policy (rulings 19, 20; Task 6: F1 to F4; Task 7: G1; Task 8: V5, V6); the owned client rules (ruling 3; Task 5: O5); no secret leaks (C2, S5, O5, G3); Sentry with the call site only (R4).
- Names: the table "Names that the tasks share" was checked against each Interfaces block: `provider`, `parse_chain_and_key`, `key_from_pem`, `validity`, `renew_at`, `covers`, `Certified`, `StoredCert`, `load_certs`, `save_cert`, `load_account`, `save_account`, `CertResolver::{new, single, set, set_all, current, watch, put_challenge, withdraw, names}`, `ACME_TLS_ALPN`, `ListenerLimits::serve`, `server_config`, `bind_all`, `TlsIo`, `TlsListener::{new, handshakes}`, `keep_socket`, `AcmeServer::{start, directory_url, directory_root, directory_root_pem, issuing_root, route, set_life, fail_next, issued, issued_count, validations, accounts, refused}`, `Step`, `Issued`, `OwnedClient::new`, `Roots`, `CertStore`, `CertRow`, `MemoryStore`, `ChallengeKind`, `Challenges::answer`, `AcmeConfig`, `issue`, `Tls::{start, resolver, challenges, certificate, reload}`, `TlsConfig`, `Mode`, `FileSource`, `TlsGuard::end`, `read_checked_file`, `FileRule`, `TlsSettings::{KEYS, resolve, on}`, `TlsModeSetting`, `file_source`, `hsts_layer`, `tls_router`, `http01_router`, `HSTS`, `AuthCertStore::of`, `TlsStarted`, `start_tls`.
- The Review Focus lines each have a test: L3/L4/V4; H1/H2/V1/V2; R3/R4/R5; L1/L2/B5; F1/F2/F3/G1/V5.
