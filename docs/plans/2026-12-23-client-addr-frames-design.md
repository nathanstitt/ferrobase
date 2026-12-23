# Client address, limit helper, frame policy of a page (TinyCld G19, G11, G73) — design

Lane: client-addr-frames. Two PRs: PR 1 = G19 (client address, `kv.limit`, testing helper). PR 2 = G11 + G73 (per-page
`frame-ancestors`, manifest `connect-src`). The TinyCld API shapes were proposals; changes from them are rulings below.

## PR 1 — G19

### The client address of a call

- **R1.** A route handler gets `ctx.client: { address: string, network: string } | null`. An RPC handler gets the same
  field. `address` is the canonical text of the address (an IPv4 address in IPv6 form is the IPv4 address).
  `network` is the limit key of the server: `a.b.c.d/32` for IPv4, the `/64` of an IPv6 address (`2001:db8:1:2::/64`).
  It is `ferrobase_auth::http::address::limit_key(ip).to_string()`.
- **R2. One rule, one computation.** The address is `client_address(peer, forwarded_for(headers), trusted_proxies)`,
  the function that the auth guard and the route limit use today. Each request computes it ONE time, in
  `admit_request`, and the SAME value goes to the class-R limit and to `ctx.client`. `RouteCaller` gets
  `fn client_address(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr` (default: the canonical peer, no
  header read) and `admit` takes the computed address instead of peer + header. `AuthRouteCaller` uses its
  `trusted_proxies`; `DevCallers` delegates (no backend: the canonical peer).
- **R3. No network peer.** A request or a socket with no peer address gets `ctx.client === null`: mostly a direct pool
  call in a Rust test. A route and an RPC function start only from HTTP or the sync socket (`TopTarget::Route`,
  `TopTarget::Rpc`). The `ctx` of a job, a hook or a cron task has no `client` key. Every HTTP route request
  has a peer (all production serves give `ConnectInfo`). Shard mode: the socket is a Unix socket with the fixed peer
  `127.0.0.1:0`, which the shard trusts as its proxy, and the router front writes exactly one `X-Forwarded-For` with
  the real client: so a shard route gets the real client. Without a trusted proxy, a server behind a proxy sees the
  proxy's address (documented, as for the auth limits).
- **R4. A package cannot read the forwarded chain.** `x-forwarded-for`, `forwarded`, `x-real-ip`, `true-client-ip` and `cf-connecting-ip` are removed from the headers
  that a JS route sees (as `authorization` and `cookie` are). Why: TinyCld's rule "a package must never read
  X-Forwarded-For itself"; a header that an untrusted peer can write is a trap. Cost if wrong: a package that wanted
  the raw chain cannot get it (none known).
- **R5. RPC.** The sync hub keeps the client address of a WebSocket connection at the upgrade (peer + forwarded-for
  of the upgrade request, by the same `client_address` and the hub's trusted proxies), and each `CallRequest` carries
  `client: Option<IpAddr>`. The v1 data API call (`data_http/call.rs`) fills it from its own `ConnectInfo` and
  headers. `RpcRequest` carries it to the JS input. A Rust RPC function gets it on `RustCall` if the type has an
  obvious place; else a note in the ledger. (TinyCld asked "if cheap"; it is one field through three structs.)

### The limit helper

- **R6. `kv.limit({ key, max, windowMs })` → `Promise<{ allowed: boolean, remaining: number, retryAfterMs: number }>`,
  and `ctx.limit` in a route and RPC ctx is the same function.** Generic: the caller makes the key, for example
  `` `forms:${ctx.client.network}` ``. A fixed window: the first counted hit starts a window of `windowMs`; a hit in
  the window counts while the count is below `max`; a refused hit does not count. Answer: allowed → `remaining =
  max - count after the hit`, `retryAfterMs = 0`; refused → `remaining = 0`, `retryAfterMs = window end - now` (at
  least 1).
- **R7. Atomic, one statement.** A new `KvOp::Limit { package, key, max, window_ms }` in `ferrobase-data/src/kv.rs`,
  applied by ONE upsert with `RETURNING` under the single writer (a `BEGIN IMMEDIATE` transaction outside a
  transaction; the writer's open transaction inside one). In a transaction a hit is part of the transaction: a
  rollback takes the hit back (documented).
- **R8. Own table, not `_kv`.** The counters live in `_kv_limits(package, key, count, window_end, PK(package,key))
  STRICT, WITHOUT ROWID`, created where `_kv` is created, trimmed where `_kv` is trimmed (an ended window is dead).
  Why: a counter must not show in `kv.list` or be overwritten by `kv.set`. Cost if wrong: one more internal table.
- **R9. Limits.** `key`: the kv key rule (1-512 bytes). `max`: whole number 1-1,000,000. `windowMs`: whole number
  1 to 30 days (the kv ttl bound). Wrong input is a `TypeError` in JS before any request.
- **R10. Concurrency test.** N parallel hits on one key with max M give exactly M `allowed`, from Rust (data core,
  threads) and from JS (parallel route calls).

### Testing

- **R11.** `ferrobase test-server` gets a repeated `--trusted-proxy <cidr>` flag (the `http.trustedProxy` of serve).
  `startServer({ trustProxy: true })` passes `--trusted-proxy 127.0.0.1/32`. `TestServer.fetchFrom(address, path,
  init)` and `SignedIn.fetchFrom(...)` send `X-Forwarded-For: <address>`; without `trustProxy` they throw an Error
  that says to set it. TinyCld's test (`submitsFrom('203.0.113.1', 6)` → 200×5 then 429; another address still 200)
  is a client test of the harness fixture.

## PR 2 — G11 + G73

- **F1. `pages.frameAncestors(pattern, fn)`** in `ferrobase:server`. `pattern` is an app page path in the route
  pattern grammar (literals and `:name`; `*name` is refused, so a sub-path never matches). A pattern whose first
  segment is `api`, `ws`, `ota`, `assets` or `_test` is refused. Only while the entry module loads. Two registrations
  of one pattern (or two that conflict in the route trie), in one package or across packages, refuse the load:
  code `registration`, message `frame_conflict: …`.
- **F2. The call.** For a GET/HEAD of a page document (the SPA fallback branch of `StaticSite::respond` only; never an
  exact file, never an asset, never `/api`) whose path matches a pattern, the server calls the function with
  `{ params, path }` and a ctx `{ params, admin: { db } }` (full authority, no user: `RouteChannels::for_listener(None)`).
  Limit: 2 s for the call (or the pool call limit if lower), 1 s to wait for a place. The request counts in class R by
  client address (R2), as a route request does.
- **F3. Fail closed.** A throw, a timeout, `server_busy`, no pool, an answer of another shape, or ANY origin that is not
  valid → `frame-ancestors 'none'` with a warn log. Answer: `'any'` → `frame-ancestors *`; `'none'` → `'none'`; an
  array of 1-32 origins, each `http://` or `https://` + host (no `*`, no userinfo) + optional port, no path (a `/`
  alone is dropped), no query or fragment; written lowercase, duplicates removed. Empty array → `'none'`.
- **F4. No cache.** Each page load calls the function: a list change shows at once. Cost: one JS call per framed page
  load, under the class-R limit.
- **F5. Headers.** The base HTML headers stay the source: the policy is the base policy with only the
  `frame-ancestors` directive replaced (every other directive byte-equal, tested). When the answer allows a frame,
  `X-Frame-Options` is removed; for `'none'` it stays `DENY`. Every other page is unchanged (`'none'` + DENY).
- **F6. Credentials.** The refresh cookie is `SameSite=Strict` and the OAuth cookie `SameSite=Lax`: a page framed on
  another site gets neither, so it runs signed out. Documented and tested on the cookie attributes.
- **F7. Static files cross-origin.** `serve` sends no CORP and no CORS header on a static file, so
  `<script src="https://server/forms-embed.js">` loads from another site; a `fetch()` in CORS mode does not (no
  `Access-Control-Allow-Origin`). `ferrobase dev` refuses cross-site loads (CORP same-origin, Sec-Fetch-Site check).
  Documented; a test checks that a public `.js` has no CORP header under `serve`.
- **F8. G73.** Manifest `csp: { connectSrc: string[] }` (both `RawManifest` and `CompiledManifest`), at most 16 origins,
  each `https`, `wss`, `http` or `ws` + host (no wildcard, no userinfo) + optional port, no path; duplicates refused;
  code `manifest_csp`. The origins of every installed package join `connect-src` of the app HTML policy (no
  duplicates), computed in `load_build`.

## Security checklist (every brief carries it; every review checks it)

1. Trust: the client address comes only from `client_address` with the configured trusted proxies; an
   `X-Forwarded-For` from an untrusted peer has no effect (test with a spoofed header). One computation per request.
2. Scope and authority: `ctx.client` is read-only and frozen; `kv.limit` touches only the calling package's rows;
   the frame callback's `admin` is full authority but its only effect is one header of one page document.
3. A frame callback cannot weaken another page: matching is per pattern, sub-paths do not match, exact files and
   assets never call it, other directives never change.
4. Fail closed: every error path of the frame call gives `'none'` + DENY; an invalid origin gives `'none'`.
5. Limits: key bytes, max, window, origin count and length, call time and place wait are bounded; the frame call
   counts in class R.
6. Races: the counter is one statement under the single writer; tested with parallel hits.
7. Durability: counters survive a restart (a table); ended windows are trimmed.
8. Header injection: an origin is checked by a strict parser before it enters a header value.
9. No new process-wide state; tasks start with ferrobase_spawn helpers; no unwrap/expect on production paths; SQL
   text is constant.
