# JS runtime, part 3c: registries and listeners: design

Date: 2026-12-14
Status: Approved by the owner 2026-12-14 (all section 14 recommendations accepted). 3c-1 (registries) and 3c-2 (listeners on loopback) are built; section 17 and section 18 say what each build changed. Sub-part 3c-3 (TLS listeners) is deferred by the owner on 2026-12-14 until an app needs a custom protocol.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 6 ("Extension points": "Registries" and "Listeners"; the question for part 3c at line 295) and the 3c row of section 12. Builds on part 3a and part 3b (`docs/specs/2026-12-06-js-runtime-3-design.md`: the pool of section 7, the open questions of section 20, the rulings of section 22), on part 1c (`docs/specs/2026-12-10-auth-1c-design.md`: the `Authenticator`, the throttle), on part 1e-1 (the keys) and on part 1e-8 (`docs/specs/2026-12-12-services-1e-design.md`, section 11.2: `Tls::certificate(name)`; plan `docs/plans/2026-12-14-services-1e-tls.md` on the branch `services-1e-tls`, not merged when this spec was written).

## 1. Goal

Part 3c gives server code two extension points that the overall design names.

- **Registries.** The core declares a named extension point. Server code gives an implementation at load time. The core reads it, or calls it, when it needs it. The core never names a package.
- **Listeners.** Server code defines a listener: a named protocol on a TCP port, such as IMAP on 993. The operator turns it on and gives the port. Rust accepts each connection, does TLS, and splits the bytes into frames. JS handles each frame as one call on the pool of part 3a.

After part 3c, an app can do these things:

- serve a line protocol (IMAP, SMTP submission, a protocol of its own) over TLS on a port of its choice, with the users and the rules of the app;
- give an implementation to an extension point that a later part of the core declares, with no change of the core for each app.

The master spec says little about each of the two. So part 3c stays small: section 2 lists each extension that it leaves for later.

## 2. Not in part 3c

| Item | Where it goes |
|---|---|
| The product registries: search sources, quota, offboard, audit, OAuth scopes | Each one comes with its core consumer, as one entry in the catalogue of section 6.2. None of the five consumers exists in the core today (section 6.1) |
| A registry implementation that runs inside a write transaction | Later, with the first registry that needs it. A hook of part 3a covers the write path today |
| The introspection endpoint that lists registries and listeners | Sub-project 7. Part 3c gives the Rust functions that it reads |
| More than one package | Sub-project 4. Until then the package is `app` (3b, ruling 4) |
| UDP | Later. No named protocol of the app needs it |
| STARTTLS (a plain connection that changes to TLS) | Later. RFC 8314 prefers implicit TLS for IMAP (993) and for mail submission (465) |
| Output that the server starts on an idle connection (IMAP `IDLE`, a notification to a connection) | Later. A client polls (`NOOP`) until then. See section 14, item 4 |
| A frame larger than 8 MiB, and a frame as a stream | Later. A mail of more than 8 MiB cannot come through SMTP `DATA` until then. See section 14, item 5 |
| A call when a connection closes (`onClose`) | Later. An app keeps short-lived data with a `ttl` in `kv` |
| A password check for a listener | Later. A peer signs in with an API token of part 1c (section 8.8) |
| The PROXY protocol (the client address from a proxy in front of a listener) | Later. A plain loopback listener behind a local TLS proxy sees each client as loopback (risk 3 of section 15) |
| A client certificate | Later |
| A listener connection that moves to the new generation at a swap | Later. A connection of the old generation closes (section 8.9) |
| A listener socket that passes to a new process (the zero-downtime restart) | Sub-project 7, with the restart of HTTP |
| A listener on the LAN in `ferrobase dev` (`--lan`) | Later. `dev` binds listeners on loopback only |
| A certificate for a name that `tls.domains` does not list | Not planned. The operator adds the name to `tls.domains` (1e-8, ruling 18) |
| HTTP on a listener | Not planned. Routes of part 3b serve HTTP |

## 3. Terms

| Term | Meaning |
|---|---|
| Registry | A named extension point that a part of the core declares in Rust |
| Catalogue | The list of registries that the binary declares. Server code cannot add a name to it |
| Entry | One implementation that server code gives to one registry |
| Data entry | An entry whose value is JSON, read one time at load |
| Function entry | An entry whose value is a function. The core calls it as a top-level call |
| Listener | A named protocol that server code defines with `listeners.define` |
| Bind | One address and one port where a listener accepts, set by the operator |
| Connection | One accepted TCP connection of a listener |
| Frame | One unit of input of a connection: a line, a fixed count of bytes, or the lines up to a terminator line |
| Listener call | One top-level call on a shared thread for one connection: `onConnect`, or `onFrame` for one frame |
| Connection state | A JSON value that Rust keeps for a connection between two listener calls |
| Connection identity | The user of a connection after `ctx.authenticate`. Rust keeps it. It is never part of the connection state |
| Close reply | Fixed bytes that a listener defines. Rust sends them before each close that the server starts |

## 4. The sub-parts

Each sub-part has its own plan, ships alone, and leaves a server that builds and passes its tests.

| # | Sub-part | Contents | Depends on |
|---|---|---|---|
| 3c-1 | Registries | The catalogue, `registries.provide`, the registry call class, a test registry (feature `test-support` only) | 3a, 3b |
| 3c-2 | Listeners on loopback (deferred) | `listeners.define`, the binds, the framer, the listener call class, the connection state, output, identity, limits, swap and stop, `dev` and `test-server`. It must call `PackageGrants::check_listeners` with the defined names at each load and refuse the bundle with `capability_missing` (sub-part 4f) | 3a, 3b, 1c |
| 3c-3 | TLS listeners (deferred) | A bind on an address that is not loopback, TLS with the certificates of `Tls::certificate(name)`, the handshake limits | 3c-2, 1e-8 merged |

3c-1 and 3c-2 do not depend on each other and can run in parallel. 3c-3 starts after 1e-8 merges.

## 5. The answer to the question of part 3c

The master spec (section 6, "Listeners") says: "A connection is pinned to one runtime and keeps its state in JS memory." It marks this as a question for part 3c, because in the pool of part 3a a runtime can be recreated because of another call (3a spec, section 20).

**The answer: the state of a connection is held in Rust and passed to each call. No runtime is pinned to a connection.**

- Each frame is one listener call on a shared thread, with a new runtime of its own, as each route call has (3a spec, section 7.1).
- A call returns the new connection state as JSON (at most 64 KiB). Rust keeps it and gives it to the next call of the same connection (section 8.6).
- The identity of the connection is in Rust, not in the state (section 8.8).
- So no fault of another call can lose the state of a connection, and a recreation of a runtime touches no connection.

The other two choices of 3a section 20 were refused:

- **Runtimes that only listeners use (pinned).** Each open connection then holds one runtime and its heap. 1,000 idle IMAP connections with a limit of 16 MiB each could hold 16 GiB. A third kind of runtime needs its own queue, limits, recreation rules and tests. A fault in a pinned runtime still loses the state, so the code must handle a lost state anyway.
- **"A recreated runtime closes its connections".** With a runtime for each call, a recreation of a runtime is rare, but a restart of a shared thread (a panic, the watchdog) ends each call of the thread. Each connection that had a call there would close. Rust-held state closes only the connection whose call ended.

The cost: each frame pays a new runtime and one load of the bundle. The 3a facts file measured 2.0 ms to 18 ms for a call with a new runtime on the Linux machine, and 66 to 139 µs on an idle runtime (3a spec, section 21, risk 10). A protocol with many small commands is slower than with a pinned runtime. Section 14, item 3 asks the owner about the default of idle runtimes. (Changed by g105, owner ruling 2 of 2026-12-23: each shared thread keeps 2 idle runtimes by default for each app, so a frame often gets an idle runtime and pays no load. The rule of section 18, item 20 for apps with listeners is gone.)

## 6. Sub-part 3c-1: registries

### 6.1 What exists

The master spec names five registries: search sources, quota, offboard, audit and OAuth scopes. Today the core has no consumer for any of them:

- **Search sources.** Part 1d gives a live search of one collection, with the rules (1d spec, section 2 puts a search over many collections in sub-project 3). A client can run one search subscription for each collection. A list of the collections that join a global search is data for the client shell, so it belongs with the manifest of sub-project 4.
- **Quota.** The core has no quota.
- **Offboard.** Part 1c deletes and disables users. It has no successor that takes over the rows of a user. No hook covers a clean-up: auth writes `users` with system writes, which run no hook, and a user delete keeps the row in the state "deleted" (1c spec, section 6a). A later part builds a core "user deleted" event and the offboard registry (owner, 2026-12-22).
- **Audit.** Part 1c has the auth events. The core had no audit log of records. Lane audit-core (2026-12-22, `docs/specs/2026-12-22-audit-core-design.md`) adds it: the registry `ferrobase.audit` and its consumer, the core collection `audit`.
- **OAuth scopes.** The OAuth-provider role is "later" in the master spec, section 4.

So part 3c builds the mechanism only, and proves it with a registry of the tests. Each product registry comes with its consumer, as one entry of the catalogue (ruling 2).

### 6.2 The catalogue

- A part of the core declares a registry in Rust with a `RegistryDecl`: its `name`, its `form` (`Data` or `Function`), its `cardinality` (`Many`, or `One` for each package), a check of the value (for `Data`) or of the result (for `Function`), for `Function` a time limit (at most the call limit of 3a, 10 s), and `max_entries` (1 to 64 for `Function`, 1 to 1,024 for `Data`): the most entries that one bundle gives it.
- The catalogue is a static list in the binary (`ferrobase_js::registries::Catalogue`). Part 3c has no entry in the product build. The feature `test-support` adds the registry `test.greeters` (a `Function` registry) and `test.labels` (a `Data` registry).
- The first core entry (lane audit-core, 2026-12-22): `ferrobase.audit` (`ferrobase_js::audit::AUDIT_DECL`), form `Data`, cardinality `Many`, `max_entries` 64 for the whole bundle. `App::catalogue` puts it before the registries of the Rust packages. A value is `{ collection, fields, parent? }` with no other member; the value check sees only that shape. The schema checks (the collection is of the package, the fields exist, no field read rule, `parent` is a required relation) run after the registrations of a load (`Registrations::check_with`), and a refused entry refuses the bundle with `audit_registration`. The design is `docs/specs/2026-12-22-audit-core-design.md`, section 3.
- A registry name is 1 to 64 bytes of `[a-z][a-zA-Z0-9]*(\.[a-z][a-zA-Z0-9]*)*`. The core names it by what it is, never by a package. (Ruling 42 of plan mail-2, 2026-12-21, permits capitals after the first letter of a part, for example `mailproto.beforeSend`.)

### 6.3 The JS API

```ts
declare module 'ferrobase:server' {
    /** The registries that the core declares. A part of the core adds each member (lane audit-core: `ferrobase.audit`). */
    export interface Registries {
        'ferrobase.audit': AuditDecl
    }

    /**
     * Gives an implementation to a registry of the core. It works only while the entry module loads. A name that the
     * core does not declare refuses the bundle (`unknown_registry`).
     */
    export const registries: {
        provide<N extends keyof Registries & string>(name: N, value: Registries[N]): void
    }
}
```

- The core adds each registry as a member of `Registries` in `server.d.ts`. For a `Function` registry the member type is a function `(input, ctx) => result | Promise<result>`. For a `Data` registry it is a JSON type.
- `registries.provide` is a registration of the table of 3a (a new `RegistrationKind::Registry`). It works only at load (3a, decision 9). The table hash covers it, so `registration_differs` covers it.
- At load Rust checks each entry: the name is in the catalogue (else `unknown_registry`); a `One` registry has at most one entry (else `registry_conflict`); a `Data` value passes its check (else `registry_value`, with the name and the path of the fault). A refused bundle never serves a call (3a, section 7.2).
- A `Data` value is copied to JSON at load, with the deep copy of 3b section 22.2. It must not hold a function.

### 6.4 A registry call

- A call of a `Function` entry is a top-level call on a shared thread, in a new class `Class::Registry`.
- The consumer calls `Pool::call_registry(name, input, caller)`. It gets one result for each entry, in registration order. One failed entry does not fail the others. The consumer decides what a failure means (the `RegistryDecl` says, for the docs).
- The input is JSON. The context has `db` (full authority), `log`, `kv`, `jobs.enqueue`, `fetch` and the timers, as an `after` hook has. When the consumer gives a caller, the context also has `user` and `as` (`db.as(user)`).
- The result is JSON. Rust checks it with the check of the `RegistryDecl`. A wrong result is a failed entry, with the `warn` event `registry_result_invalid`.
- The time limit is the limit of the `RegistryDecl`.
- Registry calls hold at most a quarter of the places of the shared threads (`--registry-calls`). A call waits for a place at most 5 s (`--registry-wait-ms`); then that entry fails with `server_busy`.
- The span is `ferrobase.registry`, with the fields `registry` and `entry` (the index), and the fields of 3a section 12.2.
- A `Data` entry is never called. `Pool::registry_data(name)` gives the values of the current generation, in registration order. At a swap a consumer reads the values again (`Pool::generation_changed()` is a watch).

### 6.5 Security rules

- Server code cannot add a registry to the catalogue. A name that the core does not declare refuses the bundle.
- A registry call has full authority as an `after` hook has. A consumer that acts for a person gives the caller, and the entry uses `ctx.as(user)` (3a section 15.3: the safe path is the short path).
- The core reads each result as untrusted JSON and checks it, as it checks each request from JS (3b section 22.2).

### 6.6 Tests that matter

1. A bundle that gives an entry to a name that the catalogue does not have is refused with `unknown_registry`. A second entry for a `One` registry is refused with `registry_conflict`.
2. Two entries of `test.greeters`: the consumer gets two results in registration order. When the first throws, the second still answers, and the first is a failed entry with the mapped stack in the log.
3. A result of the wrong shape is a failed entry with `registry_result_invalid`.
4. An entry that loops is cut at the limit of its `RegistryDecl` (the limit is set to zero in the test, and the twin with one hour ends clean). No other call of the thread fails.
5. With the places of the class full and held by a gate that the test opens, the next call waits; with a wait of zero it fails with `server_busy`.
6. `test.labels`: `registry_data` gives the values; after a swap to a bundle with other values, the watch fires and `registry_data` gives the new values.
7. A load that chooses its entries by `Math.random()` is refused with `registration_differs`.

## 7. The JS API of listeners

```ts
declare module 'ferrobase:server' {
    /** The next frame of a connection. */
    export type NextFrame =
        | 'line'                                                   // up to LF; a CR before the LF is removed too
        | { readonly bytes: number }                               // exactly this count of bytes
        | { readonly until: string }                               // the lines up to a line equal to this text

    /** What a listener call gives back. Each member is optional. */
    export interface ListenerResult<S> {
        /** The new connection state. Absent: the state does not change. At most 64 KiB of JSON. */
        readonly state?: S
        /** The form of the next frame. Absent: `'line'`. */
        readonly next?: NextFrame
        /** True: the server sends what the call wrote, then closes the connection. */
        readonly close?: boolean
    }

    export interface ListenerContext<S> {
        /** The name of the listener. */
        readonly listener: string
        /** An id of the connection, for logs. It is not secret. */
        readonly connection: string
        /** The address of the peer, as text. */
        readonly peer: { readonly address: string }
        /** The server name that the client gave in TLS, or null. Null on a plain listener. */
        readonly tls: { readonly serverName: string | null } | null
        /** The connection state. Null before the first call returns a state. */
        readonly state: S | null
        /** The user of the connection, after `authenticate`. Null before. */
        readonly user: Caller | null
        /** `db.as(user)`. It throws `unavailable_here` while `user` is null. */
        readonly db: UserDb & ReadDb
        /** Full authority. */
        readonly admin: { readonly db: Db }
        /**
         * Checks a bearer (an API token or an access token of part 1c). On success the connection has this user for
         * each later call, and the promise gives the user. On failure it throws `invalid_token`.
         */
        authenticate(token: string): Promise<Caller>
        /** Sends bytes to the peer (a text is sent as UTF-8). The promise resolves when the server took the bytes. */
        write(data: string | Uint8Array): Promise<void>
    }

    export interface ListenerDefinition<S> {
        /** The port that the listener asks for, such as 993. The operator can give another one. */
        readonly port: number
        /** The longest line, in bytes, without its end. Default 8 KiB, at most 64 KiB. */
        readonly maxLine?: number
        /** The longest frame of the forms `bytes` and `until`, in bytes. Default 1 MiB, at most 8 MiB. */
        readonly maxFrame?: number
        /** The longest time with no complete frame, in ms. Default 5 minutes, at most 1 hour. */
        readonly idleMs?: number
        /** Fixed bytes that the server sends before each close that it starts (busy, a limit, a swap, a stop). */
        readonly closeReply?: string
        /** One call when a connection opens, before the first frame. It can write a greeting. */
        onConnect?(ctx: ListenerContext<S>): ListenerResult<S> | void | Promise<ListenerResult<S> | void>
        /** One call for each frame. */
        onFrame(frame: Uint8Array, ctx: ListenerContext<S>): ListenerResult<S> | void | Promise<ListenerResult<S> | void>
    }

    /**
     * Listeners: `define` works only while the entry module loads. `name` is `[a-z][a-z0-9-]*`, at most 32 bytes, unique
     * in the bundle; a bundle has at most 16 listeners. A listener accepts nothing until the operator binds it
     * (`listeners.bind`).
     */
    export const listeners: {
        define<S = unknown>(name: string, definition: ListenerDefinition<S>): void
    }
}
```

An example: a small line protocol.

```ts
import { listeners } from 'ferrobase:server'

listeners.define<{ greeted: boolean }>('hello', {
    port: 7000,
    closeReply: 'BYE\r\n',
    async onConnect(ctx) {
        await ctx.write('HELLO\r\n')
        return { state: { greeted: true } }
    },
    async onFrame(frame, ctx) {
        const line = new TextDecoder().decode(frame)
        if (line.startsWith('AUTH ')) {
            const user = await ctx.authenticate(line.slice(5))
            await ctx.write(`OK ${user.id}\r\n`)
            return
        }
        if (line === 'QUIT') {
            await ctx.write('BYE\r\n')
            return { close: true }
        }
        await ctx.write('ERR\r\n')
    },
})
```

## 8. Sub-part 3c-2: listeners on loopback

### 8.1 Where the parts live

- A new crate, `ferrobase-listen`, holds the accept loops, the framer, the connection table, the limits and the plain and TLS acceptors. It knows the pool only through a trait, `ListenerCalls`, so that its tests run with no QuickJS.
- `ferrobase-js` holds the registration (`RegistrationKind::Listener`), the call class `Class::Listener`, the context of a listener call and the side request `listener.write`.
- The binary holds the keys, the binds, the wiring to the `Authenticator` and the throttle of 1c, and the ready line.

### 8.2 The definition and the binds

- `listeners.define` is a registration of the table of 3a. The table hash covers it. Rust checks the name, the count (at most 16), and each option against its range at load (else `listener_definition`, with the name and the option).
- A listener accepts nothing until the operator binds it. The key is `listeners.bind` (repeat; flag `--listen`, env `FERROBASE_LISTENERS_BIND`). Each value has one of two forms:
  - `<name>`: bind each address of `tls.bind` on the port of the definition, with TLS (3c-3).
  - `<name>=<address>:<port>` or `<name>=<address>:<port>/plain`: bind one address. `/plain` is permitted only on a loopback address. An IPv6 address is written in brackets (`imap=[::1]:1993/plain`).
- In 3c-2 only the form with `/plain` on a loopback address exists. Each other bind is refused at the start with `listener_needs_tls` until 3c-3 is built.
- At the start, before the ready line, the binary checks each bind and then binds it. The start stops, with the value and the key, when:
  - the name is not a listener of the bundle (`listener_unknown`);
  - two binds, or a bind and `http.port`, `tls.port` or `tls.httpPort`, use the same port on addresses that overlap (`listener_port_conflict`; `0.0.0.0` overlaps each IPv4 address, `::` each IPv6 address);
  - the OS refuses the bind (`listener_bind`, with the OS error; a port below 1024 needs `CAP_NET_BIND_SERVICE`, and the README says so).
- An IPv6 address is bound with `IPV6_V6ONLY`, as the TLS listener of 1e-8 does (1e-8, ruling 7).
- Each bind is one `info` line `listener_bound` with the name, the address, the bound port and `tls` true or false.

### 8.3 The life of a connection

1. Rust accepts the TCP connection. It checks the caps of section 8.10 and the throttle class L (section 8.11). A refusal closes the socket with no byte and one `debug` line with the reason.
2. For a TLS bind, Rust does the handshake (3c-3).
3. Rust takes a hold on the current generation (as a route does, 3b ruling 31). The connection runs on that generation to its end.
4. When the definition has `onConnect`, Rust runs it as a listener call.
5. Rust reads the next frame in the form that the last call gave (`'line'` at the start). Rust reads nothing while a call of the connection runs: one call at a time for each connection, in the order of the frames. The TCP window holds back a client that sends more.
6. Rust runs `onFrame` with the frame. Then it goes back to step 5.
7. The connection ends when a call returns `close: true`, when the peer closes, at a limit, at a swap or at the stop.

### 8.4 Frames

- **`'line'`.** The bytes up to the next LF. The LF is removed, and a CR just before it is removed too. A line longer than `maxLine` before its LF is an overflow.
- **`{ bytes: n }`.** Exactly `n` bytes. `n` is 1 to `maxFrame`. Another value is a wrong result (section 8.5). For an IMAP literal (`{123}`), the call writes its continuation line and returns `{ next: { bytes: 123 } }`.
- **`{ until: text }`.** The lines up to the first line equal to `text` (compared without the line end). The frame holds those lines with their line ends; the terminator line is not in the frame. `text` is 1 to 64 bytes of ASCII with no CR and no LF. More than `maxFrame` bytes before the terminator is an overflow. For SMTP `DATA`, the terminator is `.`, and the call removes the dot stuffing.
- The framer works on bytes. It never decodes text. A frame is given to JS as a `Uint8Array`, and its bytes count against the memory of the call (3b section 22.2).
- **An overflow** sends the close reply and closes the connection, with the `debug` line `listener_frame_too_large`. The framer does not read the rest of the frame.
- **A frame time limit.** A frame must be complete 60 s after its first byte (`listeners.frameMs`). Else the connection closes with the close reply (`listener_frame_slow`). A client that sends one byte at a time is cut by this limit.
- **The idle limit.** With no first byte of a frame for `idleMs` after the last call ended, the connection closes with the close reply (`listener_idle`).

### 8.5 Listener calls

- A listener call is a top-level call on a shared thread, in the new class `Class::Listener`. It is a call of a runtime of its own, as a route call is (3a section 7.1). It has the context of section 7, the globals of 3b, and the limits of a call on a shared thread (16 MiB, the turn limit of 1 s).
- The time limit of one call is `listeners.callLimitMs` (default 10 s, at most 10 min).
- **Places.** Listener calls hold at most a quarter of the places of the shared threads (`listeners.calls`). Route calls and listener calls together hold at most half of the places, so `after` runs always keep the other half (3b ruling 12 stays true).
- A call waits for a place at most `listeners.waitMs` (default 5 s, at most 1 min). Then the connection gets the close reply and closes, with one `warn` line `listener_busy` for each connection.
- **The result.** `undefined` is the empty result. An object is read with own data properties only (3b section 22.2, `ownOption`). Each other value, an unknown member, a `next` out of range, or a state over 64 KiB is a wrong result: the connection closes with the close reply, and the log gets a `warn` line `listener_result_invalid` with the member at fault.
- **A throw, a time-out, out of memory, or a restart of the thread** ends the call as 3a says (section 7.4), and the connection closes with the close reply. The error, with the mapped stack, is an `error` event in the span of the call. The protocol gets no error text: the app catches its own errors when it wants to answer `BAD` and go on.
- In the writer scope of a call (inside `db.transaction`), `ctx.write` and `ctx.authenticate` throw `unavailable_here`, as each side request does (3b ruling 34).

### 8.6 The connection state

- The state is the JSON of the `state` member of a result. Rust copies it with the deep copy of 3b section 22.2 (a depth of 64, no cycle). At most 64 KiB of JSON text (`listener_result_invalid` above).
- Rust keeps the state with the connection and gives a parsed copy to the next call as `ctx.state`. A result with no `state` keeps the state that is there.
- Rust never reads the state. It is data of the app, and nothing of the server trusts it.
- The state ends with the connection. It is not stored on disk.

### 8.7 Output and back-pressure

- `ctx.write(data)` is a side request (`listener.write`). Rust takes the connection from the call, never from the text of the request (as `RouteIdentity` in 3b ruling 6). A call can write only to its own connection.
- Each connection has an output buffer of at most 256 KiB. The bytes in it count against `listeners.bufferMb`, the same total as the frames. `write` resolves when its bytes are in the buffer. When the buffer is full, or the total is full, `write` waits until the socket takes bytes. A peer that reads slowly holds the call, and the call limit ends it. Then the connection closes.
- A write of more than 1 MiB at one time is split by the JS half into pieces of at most 64 KiB.
- After a call ends, Rust sends what is left in the buffer before it reads the next frame. With `close: true`, Rust sends the rest and then closes. The rest must be sent in `listeners.frameMs`; else the connection is cut.
- A `write` after the call ended (a promise that the call did not await) is work in flight: the call ends `Floating`, as 3a section 7.3 says, and the connection closes.

### 8.8 The identity of a connection

- Before `authenticate`, `ctx.user` is null and `ctx.db` throws `unavailable_here`. `ctx.admin.db` has full authority, as in a route.
- `ctx.authenticate(token)` checks the token with the `Authenticator` of 1c, as a route checks its bearer (3b ruling 28). A failure throws `invalid_token` and counts one failure in the throttle class T for the peer address. A success keeps the identity with the connection in Rust and returns the user.
- A later `authenticate` on the same connection replaces the identity.
- Before each listener call, and before each write, `begin` and commit of the call, Rust checks the identity again, as for a socket frame: the session is alive, the user is not disabled, the role is current, an API token is not revoked or past its end, an access token is not past its end. A check that fails drops the identity: the call starts with `ctx.user` null, or the write fails with `session_ended`.
- The scopes of an API token apply as in a route: a write needs the scope `write` (`insufficient_scope`).
- The mail client of a user signs in with an API token, as an app password. An access token of 600 s is not useful for a long connection. The help of the app says so.

### 8.9 The swap and the stop

- A connection runs on the generation of its accept (section 8.3) and holds it.
- At a swap, a connection of the old generation with no call in flight gets the close reply and closes at once. A connection with a call in flight closes when the call ends. The call limit bounds the time (10 s by default). This replaces the 30 s drain of the master spec (section 12, item 3 below).
- New connections go to the new generation.
- A listener that the new bundle does not define keeps its socket. Each new connection on it closes at once with no byte, and the log gets one `warn` line `listener_not_defined` at the swap. A listener that the new bundle adds is not bound until a restart: one `warn` line `listener_not_bound` at the swap. A swap is never refused because of listeners.
- At the stop of `serve`, each listener stops accepting, each connection gets the close reply and closes, and the calls in flight are cut, as 3a says for a stop. The log gets one `info` line `listeners_stopped` with the count of connections that were closed.

### 8.10 Limits and settings

Each setting is a key of 1e-1 and a flag of `serve`, `dev` and `test-server`, unless the table says otherwise.

| Key | Default | Largest | Meaning |
|---|---|---|---|
| `listeners.bind` (repeat; flag `--listen`) | none | 64 values | The binds of section 8.2. A deployment key; `dev` and `test-server` bind by themselves (section 8.13) |
| `listeners.maxConnections` | 1,024 | 100,000 | Open connections of all listeners |
| `listeners.maxConnectionsPerAddress` | 32 | 10,000 | Open connections of one peer address (/32, or /64 for IPv6, as the throttle keys of 1c) |
| `listeners.calls` | a quarter of the places | the places | Listener calls at one time (section 8.5) |
| `listeners.waitMs` | 5,000 | 60,000 | Wait of a listener call for a place |
| `listeners.callLimitMs` | 10,000 | 600,000 | Time limit of one listener call |
| `listeners.frameMs` | 60,000 | 600,000 | Time from the first byte of a frame to its end; also the time to send the rest of the output |
| `listeners.bufferMb` | 256 | 65,536 | Bytes of frames and of output buffers that Rust holds for all connections. A frame that cannot reserve its bytes waits: Rust reads no more of that socket. A `write` that cannot reserve waits (section 8.7) |
| `listeners.handshakeMs` (3c-3) | 10,000 | 60,000 | Time limit of one TLS handshake |

Constants: 64 KiB of connection state; 256 KiB of output buffer for each connection; 16 listeners in a bundle; 256 connections in a handshake at one time (as 1e-8, ruling 9).

The options of a definition (section 7) are checked at load: `maxLine` 1 to 64 KiB, `maxFrame` 1 to 8 MiB, `idleMs` 1 s to 1 h, `closeReply` at most 512 bytes, `port` 1 to 65,535.

### 8.11 Throttle

- A new class L of the throttle of 1c: each accepted connection, by peer address. 600 connections in 5 minutes, as class G. A connection above it is closed with no byte.
- `authenticate` failures count in class T (opaque tokens: failures by client address), as a bearer that fails at a route does.

### 8.12 Observability

- The span of a listener call is `ferrobase.listener`, with the fields `listener`, `connection`, `call` (`connect` or `frame`) and the fields of 3a section 12.2.
- No log line holds a frame byte, a written byte, the connection state or a token. The peer address is in `debug` lines only.
- `info`: `listener_bound`, `listeners_stopped`. `warn`: `listener_busy`, `listener_result_invalid`, `listener_not_defined`, `listener_not_bound`. `debug`: each open and each close, with the reason (`peer`, `close`, `idle`, `frame_slow`, `frame_too_large`, `cap`, `address_cap`, `throttle`, `swap`, `stop`, `call_failed`, `session_ended`).
- An `error` of a listener call (a throw, a load failure) goes to Sentry by the path of 1e-4: the call site only, with no frame and no state.
- `ferrobase-listen` keeps counts (`ListenerCounts`: open, accepted, refused by reason, closed by reason) for tests and for the metrics of sub-project 7.

### 8.13 `dev` and `test-server`

- `ferrobase dev` binds each listener of the bundle on `127.0.0.1` with a free port, plain. The flag `--listen <name>=<port>` gives a fixed port. A swap of `dev` follows section 8.9, so a save of a file closes the connections of the old code.
- `ferrobase test-server` binds each listener on `127.0.0.1` with a free port, plain. The JSON line gets `"listeners": { "<name>": <port> }`. `@ferrobase/client/testing` gives `server.listeners.<name>` as `{ host, port }`. A test connects with `node:net`.
- In `test-server`, the time limits of a listener (idle, frame) run on the shifted clock of 3b ruling 27, so `server.clock.advance(ms)` moves them. The call limit stays on the real timer, as the hook limits do.
- The README of the example app gets one listener (the `hello` example of section 7) with a vitest test that connects, signs in with a token of `server.signIn`, and sends `QUIT`.

### 8.14 Security rules

- A listener accepts nothing until the operator binds it. A bind on an address that is not loopback needs TLS (3c-3). There is no flag that lets plain bytes leave the host.
- Server code has no socket API. A call reaches only its own connection, through `ctx.write`. Rust takes the connection and the identity from the call, never from the request text.
- The identity is never in the connection state. The state is app data that Rust does not read.
- Each limit of section 8.10 bounds one resource: connections, connections of one address, accepts of one address, Rust bytes of frames, the time of a frame, the idle time, the time and the memory of a call.
- A wrong result, a throw or a limit closes the connection. The server never goes on with a protocol state that it cannot trust.
- No log line holds a frame, an output byte, the state or a token.
- A listener port can never be the port of HTTP (`listener_port_conflict`), so HTTP clients never reach a listener by mistake, and the HTTP rules of the server (HTTP/1.1 only, `HeadTimeoutIo`) do not apply to a listener. The frame limits of section 8.4 replace the head limit.

### 8.15 Tests that matter

1. **The framer, as a pure function**: a line split over many reads; CRLF and LF; a CR in the middle of a line stays; a line at `maxLine` and one byte over it; `bytes` with the frame split into one-byte reads; `until` with the terminator in the middle of a read; a terminator text inside a longer line does not end the frame.
2. **One byte at a time.** A client that sends one byte of a frame and then nothing: the frame limit cuts it (a limit of zero in the test; the twin with one hour stays open).
3. **The state.** Three frames: each call sees the state of the call before. A call with no `state` keeps it. A state of 64 KiB plus one byte closes the connection with `listener_result_invalid`.
4. **The pinned question.** A loop in a route call on the same shared thread restarts the thread (the watchdog, as in 3a): a connection with no call in flight keeps its state and its next call sees it.
5. **Identity.** `authenticate` with a good API token, then `ctx.db` reads with the rules of the user. A wrong token throws `invalid_token` and counts in class T. A revoke of the token between two frames: the next call has `ctx.user` null. A disable of the user during a call: the next write of the call fails with `session_ended`.
6. **The state cannot forge an identity.** A state of `{ user: "<other id>" }` changes nothing: `ctx.user` stays null.
7. **Back-pressure.** A peer that reads nothing: `write` waits when the buffer is full, the call limit ends the call (a limit of zero; the twin with one hour stays held by a gate), and the connection closes.
8. **Places.** With the places of the class held by gates, the next connection waits, and with a wait of zero it gets the close reply and closes, with `listener_busy`. `after` runs still get their half while route and listener calls hold theirs.
9. **Caps.** Connection `maxConnections + 1` and `maxConnectionsPerAddress + 1` are closed with no byte. The counts say why.
10. **The swap.** One idle connection and one with a call held by a gate: at the swap the idle one gets the close reply at once; the busy one closes when the test opens the gate. A new connection runs the new code. A listener that the new bundle drops closes new connections with no byte.
11. **Binds.** A bind of an unknown name, a bind on `http.port`, two binds on one port, a plain bind on a LAN address: each stops the start with its code and the key.
12. **No bytes in logs.** A test log subscriber reads each line of a session that sends a token and a secret text: neither appears.
13. **`test-server`.** The JSON line has the port of each listener; the vitest test of the example app passes; `clock.advance` past `idleMs` closes an idle connection.

## 9. Sub-part 3c-3: TLS listeners

- A bind of the form `<name>`, and a bind of the form `<name>=<address>:<port>` with no `/plain`, uses TLS. A TLS bind needs `tls.mode` `acme` or `files` (else the start stops with `listener_needs_tls`).
- **The certificates.** A TLS listener serves each name of `tls.domains`, chosen by the server name of the client; with no server name, the first name. Rust gets each certificate with `Tls::certificate(name)` of 1e-8 and builds a resolver from the receivers, so a renewal reaches new handshakes at once. An unknown server name aborts the handshake, as on the HTTPS listener (1e-8, ruling 12). A name that `tls.domains` does not list gets no certificate (1e-8, ruling 18).
- **The handshake.** TLS 1.2 and 1.3, the provider `ring`, no client certificate, no ALPN list (a client's ALPN offer is ignored). The TLS-ALPN-01 challenge of ACME is served only on `tls.port`, never on a listener. Each handshake has the limit `listeners.handshakeMs` (10 s). At most 256 connections are in a handshake at one time; a place is taken before the accept (the model of 1e-8, ruling 9). A failed handshake is a `debug` line with no other text.
- The TLS code is the acceptor of `ferrobase-tls` with a server configuration of its own. `ferrobase-listen` adds no TLS crate.
- `ctx.tls.serverName` gives the server name of the client to JS, so one listener can serve two domains.
- **Tests that matter:**
  1. With `tls.mode = files` and a chain of an `rcgen` CA for `a.example` and `b.example`, a client with the server name `b.example` gets the leaf of `b.example`, and `ctx.tls.serverName` is `b.example`. An unknown name aborts.
  2. A renewal (a new value on the watch of `Tls::certificate`) reaches the next handshake; an open connection keeps its session.
  3. A client that connects and sends no `ClientHello` is cut by the handshake limit (a limit of zero; the twin with one hour stays open). 256 silent clients hold the queue; the 257th waits until one closes.
  4. A bind on the host's own address that is not loopback (the method of 1e-8, ruling 26) with TLS works; the same bind with `/plain` stops the start with `listener_needs_tls`.
  5. A client that offers only `acme-tls/1` gets the normal certificate, never a validation certificate.

## 10. Errors and codes

| Code | Where | Meaning |
|---|---|---|
| `unknown_registry` | load | `registries.provide` with a name that the catalogue does not have |
| `registry_conflict` | load | A second entry for a registry of cardinality `One`, or more entries than the `max_entries` of the registry |
| `registry_value` | load | A data entry failed the check of its registry |
| `registry_result_invalid` | log (`warn`) | A function entry gave a result of the wrong shape |
| `registry_entry_failed` | log (`error`) | A function entry threw, ran too long or ran out of memory |
| `registry_busy` | log (`warn`) | A function entry found no place in `registry_wait` (5 s); the consumer gets `server_busy` |
| `registry_unavailable` | log (`warn`) | A function entry found no place because the pool ended or its generation has no thread (`EntryOutcome::Unavailable`) |
| `unknown_registry`, `registry_form` | consumer (Rust) | `RegistryError`: a consumer asked for a registry that the catalogue does not have, or called a data registry or read a function registry |
| `listener_definition` | load | A listener name, count or option out of range, or two listeners of one name |
| `listener_unknown`, `listener_port_conflict`, `listener_bind`, `listener_needs_tls` | start | Section 8.2 and section 9 |
| `listener_busy`, `listener_result_invalid`, `listener_not_defined`, `listener_not_bound` | log (`warn`) | Sections 8.5 and 8.9 |
| `invalid_token`, `session_ended`, `insufficient_scope` | JS | Section 8.8, with the meanings of 3b |
| `unavailable_here` | JS | `ctx.db` with no user; `ctx.write` or `ctx.authenticate` in the writer scope; `registries.provide` or `listeners.define` after the load |
| `server_busy` | consumer | A registry call that found no place in time |

## 11. Test rules

These rules apply to each task of the three plans, as in 3a section 16 and the 1e-8 plan:

- No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time.
- A test waits on an event: an answer, a frame that the peer reads, a log line, a count of `ListenerCounts`, a watch, a gate that the test opens, a process exit.
- A time limit is tested with a limit of zero (the cut) and a twin of one hour (no cut), or on a clock that only the test moves (`TestClock`, the shifted clock of `test-server`). Never with a short real time.
- A held step is a gate: a listener call or a registry entry that awaits a Rust future that the test completes.
- A test server binds `127.0.0.1:0`. The one exception is test 4 of section 9 (the host's own address, as 1e-8, ruling 26).
- Each new test fails first on an assertion, not only on a compile error.

## 12. Changes to the overall design

Changes 1, 2, 3 and 5 were made in `docs/specs/2026-11-30-ferrobase-design.md` by the plan of 3c-2 (section 18, item 21). Change 4 was already in that spec after 3c-1.

| # | The master spec says | It will say | Where |
|---|---|---|---|
| 1 | "A connection is pinned to one runtime and keeps its state in JS memory. This is a question for part 3c" | "Each frame is one call on a shared thread. The state of a connection is JSON that Rust keeps and gives to each call (part 3c)" | Section 6, "Listeners" |
| 2 | "Rust accepts the connection, does TLS, and splits lines or frames" | The same, with the three frame forms (a line, a count of bytes, the lines up to a terminator line) | Section 6, "Listeners" |
| 3 | "On a pool swap, the old pool drains with a deadline (30 s), then closes its connections" | "At a swap, an idle connection of the old generation closes at once, and a busy one when its call ends (the call limit, 10 s)" | Section 6, "Listeners" |
| 4 | "The core declares named extension points (search sources, quota, offboard, audit, OAuth scopes)" | The same, and: "Part 3c builds the mechanism. Each named registry comes with its core consumer" | Section 6, "Registries" |
| 5 | The 3c row has no state | The row points to this spec | Section 12 |

## 13. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: part 3c is three sub-parts (registries; listeners on loopback; TLS listeners), each with its own plan — each ships alone; only TLS waits for 1e-8 — a different split costs only the order of the plans.
2. Ruling: 3c builds the registry mechanism and no product registry — none of the five named registries has a consumer in the core today (section 6.1), and an entry with no consumer cannot be tested end to end — the first real consumer can find that the mechanism does not fit it, and must change it.
3. Ruling: the catalogue of registries is a static list in Rust; server code cannot add a name — the master spec: "the core declares"; a typo of an app is a load error, not a silent entry — an app cannot make an extension point for another app (sub-project 4 can add that).
4. Ruling: a registry entry is data (read one time at load) or a function (a top-level call on a shared thread in its own class, `Class::Registry`, with a quarter of the places) — a list of names needs no call, and a call of a function needs the limits of a call — a registry that must run inside a write transaction needs a third form later.
5. Ruling: `registries.provide(name, value)` at load only, in the table of 3a, under its hash — the same rule as hooks, jobs, cron and routes (3a decision 9) — none known.
6. Ruling: the answer to the pinned question is "the state is held in Rust and passed to each call"; each frame is one call on a shared thread with a new runtime — no third kind of runtime, no state lost by the fault of another call, and the pool of 3a stays as it is (section 5) — each frame pays a runtime and a load (2 ms to 18 ms on the Linux machine with no idle runtimes).
7. Ruling: the connection state is JSON of at most 64 KiB, copied with the deep copy of 3b — a protocol session state is small (a selected mailbox, a counter, a phase); JSON is what crosses between Rust and JS today — an app whose state is larger keeps it in `kv` with a key of `ctx.connection`.
8. Ruling: one call at a time for each connection, in the order of the frames; Rust reads no frame while a call of the connection runs — the order of a protocol is the order of its commands; the TCP window gives back-pressure for free — a pipelining client gets its answers one after the other, not at the same time.
9. Ruling: three frame forms, `'line'`, `{ bytes }` and `{ until }`, chosen by the result of the call before — IMAP literals need `bytes`, SMTP `DATA` needs `until`, and the master spec says "lines or frames" — a binary protocol with a length prefix needs two calls for each frame (`bytes: 4`, then `bytes: n`).
10. Ruling: a frame is at most 8 MiB, in memory, as a `Uint8Array` that counts against the 16 MiB of the call — half of the memory of a call leaves room for the work on it; streams of frames are not built yet — a mail of more than 8 MiB cannot come through SMTP until frames can be streams (section 14, item 5).
11. Ruling: a wrong result, a throw, a time-out or an overflow closes the connection after the close reply — the server cannot know the state of the protocol after a fault — an app that wants to answer `BAD` and go on must catch its own errors.
12. Ruling: one fixed `closeReply` for each listener, for each close that the server starts — IMAP (`* BYE`) and SMTP (`421`) each have one line for "the server closes"; no JS runs at a close — an app cannot give a different text for each reason.
13. Ruling: no `onClose` call — a call at each close is a call at the stop and at a swap, which 3a does not wait for; Rust-held state needs no clean-up — an app that keeps data for a connection in `kv` needs a `ttl`.
14. Ruling: output is `ctx.write`, a side request with a buffer of 256 KiB for each connection and a wait when it is full — the call limit bounds a slow reader; a large answer (an IMAP `FETCH`) is sent in pieces — a client that reads slowly ends the call and the connection at 10 s.
15. Ruling: the identity of a connection is in Rust; `ctx.authenticate(token)` checks a bearer of 1c; Rust checks it again before each call and each write, as a socket and a route do — one code path for identity; the state cannot forge it — a mail client needs an API token as its password, not the password of the user.
16. Ruling: no password check for listeners in 3c — a password oracle on a port needs its own throttle and MFA rules, which 1c designs for HTTP only — users make an API token for each mail client.
17. Ruling: listener calls hold at most a quarter of the places, and route and listener calls together at most half — `after` runs keep their half (3b ruling 12) — a deployment with many connections and many routes can see `listener_busy` earlier than with a share of its own.
18. Ruling: a listener accepts nothing until the operator binds it with `listeners.bind` — a port is a decision of the deployment (firewall, other services); the code only asks — an operator must add one value for each listener.
19. Ruling: `listeners.bind` has two forms: `<name>` (the asked port on the addresses of `tls.bind`, with TLS) and `<name>=<address>:<port>[/plain]` — the short form is the normal case, the long form is for a test, a proxy or a second port — a value syntax of our own in one key.
20. Ruling: plain bytes only on a loopback address; each other bind needs TLS — the plain HTTP rule of the README protects tokens on the wire; a listener carries tokens too — an operator with a TLS proxy on another host must run the proxy on the same host.
21. Ruling: a bind on a port of HTTP (`http.port`, `tls.port`, `tls.httpPort`) or of another listener on an overlapping address stops the start — a silent conflict gives the port to whoever binds first — none known.
22. Ruling: a TLS listener serves each name of `tls.domains` by SNI, through `Tls::certificate(name)`, with no new key — one list of names for the operator, and 1e-8 already orders a certificate for each — a listener cannot have a name that the HTTPS listener does not have.
23. Ruling: implicit TLS only, no STARTTLS — RFC 8314 prefers implicit TLS for IMAP and submission; STARTTLS has had many faults of downgrade and of buffered plain text — a client that knows only STARTTLS (port 143 or 587) cannot connect.
24. Ruling: no ALPN on a listener, and the ACME challenge only on `tls.port` — a listener protocol has no ALPN name, and a validation certificate must never come from a listener — none known.
25. Ruling: a connection runs on the generation of its accept; at a swap an idle one closes at once and a busy one when its call ends — the code that reads the state can differ in the new bundle; the master spec says "clients reconnect" — each save in `dev` and each deploy closes each listener connection.
26. Ruling: a swap is never refused because of listeners; a dropped listener closes new connections, an added one waits for a restart — the sockets belong to the process, not to a generation, and a bind at a swap could fail with no way back — a new listener needs a restart of `serve`.
27. Ruling: a new crate `ferrobase-listen`, which knows the pool through a trait — the framer, the caps and the accept loops get fast tests with no QuickJS — one more crate.
28. Ruling: a new throttle class L (600 connections in 5 minutes for each address), and `authenticate` failures in class T — a connection flood must not spend the budget of sign-in (G) or of routes (R) — a large NAT of mail clients can reach 600 in 5 minutes.
29. Ruling: `dev` and `test-server` bind each listener on loopback with a free port, plain, and print the ports — a test needs no TLS to test a protocol; the TLS code has its own tests (section 9) — a bug that only TLS shows is not found by an app's own tests.
30. Ruling: the idle and frame limits run on the shifted clock in `test-server`; the call limit stays on the real timer — as 3b ruling 27 for timers and hooks — none known.
31. Ruling: no log line holds a frame byte, an output byte, the state or a token; the peer address only in `debug` — mail and credentials pass through listeners — a fault of a protocol is harder to see in production logs.

## 14. For the owner

Each item is decided above. The owner can veto it. Each item has a recommendation.

1. **Ruling 2: registries as a mechanism with no product registry.** The alternative is to build one consumer in 3c (offboard with a successor, or a global search). Recommendation: accept. Each consumer is a feature of its own part, and the test registry proves the call form now.
2. **Ruling 6 and section 12, item 1: Rust-held state, not a pinned runtime.** This changes a sentence of the master spec. Recommendation: accept. It is the only choice of 3a section 20 that needs no third kind of runtime.
3. **The cost of a runtime for each frame.** With `--shared-idle-runtimes 0` (the default of 3a), each frame loads the bundle (2 ms to 18 ms). Recommendation: keep the default at 0 in 3c, and let the plan of 3c-2 measure a frame of the example app; if one frame takes more than 2 ms, set a default above 0 when a bundle defines a listener.
4. **No server-started output (IMAP `IDLE`).** A mail client then polls with `NOOP`. Recommendation: accept for 3c, and add a part for `listeners.notify(topic)` (Rust calls `onNotify` for each connection that asked for the topic) when the mail package starts its IMAP server.
5. **Frames of at most 8 MiB, not streams.** SMTP `DATA` cannot take a mail over 8 MiB. Recommendation: accept for 3c; a frame as a `ReadableStream` (the reader of the stream routes of 3b) is the first addition when the mail package needs inbound mail.
6. **Rulings 20 and 23: TLS on each address that is not loopback; implicit TLS only.** Recommendation: accept. Both are hard to take back after deployments rely on plain ports.
7. **Ruling 25: connections close at each swap.** Recommendation: accept. The alternative (a connection moves to the new generation, with its state) needs the app to read the state of the old code.
8. **Ruling 16: no password check on a listener.** Users make an API token for a mail client. Recommendation: accept, and design a password check with MFA rules in its own part if users ask for it.
9. **Ruling 19: the syntax of `listeners.bind`** (an operator writes it in each deployment). Recommendation: accept.
10. **Section 12: the five changes of the master spec.** Recommendation: accept, and make them when the plan of 3c-2 is approved.

## 15. Open risks

1. **The cost of each frame** (section 14, item 3). No real app bundle exists. A protocol with many small commands on a large bundle can be slow until idle runtimes are on.
2. **3c-3 waits for 1e-8.** The 1e-8 plan is not merged. A change of `Tls::certificate(name)` or of the acceptor of `ferrobase-tls` changes 3c-3.
3. **A plain loopback listener behind a local TLS proxy** sees each client as a loopback peer. The per-address caps, class L and class T then count all clients as one. The README must say so until the PROXY protocol exists.
4. **A slow reader holds a place** for up to the call limit (10 s by default). Many slow readers can fill the quarter of the places, and other connections get `listener_busy`.
5. **One total for frames and output** (`listeners.bufferMb`). A few connections that read slowly can fill the total, and then the frames of other connections wait. The call limit frees the total in 10 s at most, but under such a load each connection is slow.
6. **The arenas of QuickJS** (3a risk 14) are not counted in the memory of a call, so a frame of 8 MiB can hold more real memory than its limit says.
7. **An IPv6 /64 per-address key** groups many clients of one network. A provider that gives one /64 to many users makes them share caps.

## 16. Crates

| Crate | Sub-part | Change |
|---|---|---|
| `ferrobase-js` | 3c-1, 3c-2 | `registries.rs` (the catalogue, the checks, the call), `listener_call.rs` (the context, the result, the side request `listener.write`), `RegistrationKind::Registry` and `RegistrationKind::Listener` in `table.rs`, `Class::Registry` and `Class::Listener` in `shared.rs`, the JS half in `server_module.js` |
| `ferrobase-listen` (new) | 3c-2, 3c-3 | The accept loops, the framer, the connection table, the caps, the output buffers, the plain and TLS acceptors, `ListenerCounts`, the trait `ListenerCalls` |
| `ferrobase-tls` | 3c-3 | None, or one public function for a server configuration with no ALPN (the plan of 3c-3 decides, after 1e-8 merges) |
| `ferrobase-auth` | 3c-2 | The throttle class L |
| `ferrobase-config` | 3c-2 | The keys of section 8.10 |
| `ferrobase` (the binary) | 3c-2, 3c-3 | The binds and their checks, the wiring of the `Authenticator`, the ready line of `test-server`, the flags of `dev` |
| `client` | 3c-1, 3c-2 | `server.d.ts` (`Registries`, `registries`, `listeners` and their types), `@ferrobase/client/testing` (`server.listeners`) |

No new crate of crates.io. `tokio`, `rustls`, `tokio-rustls` and `ipnet` are in the workspace already.

## 17. Sub-part 3c-1: the rulings, and what the build changed

Date: 2026-12-14. Plan: `docs/plans/2026-12-14-js-3c1-registries.md`; facts: `docs/plans/2026-12-14-js-3c1-registries-facts.md`. Each item is a ruling of the plan (the number of the plan is in brackets). An item that says "Departure" differs from sections 6.2 to 6.4 or 10 above. A line "*Built as:*" says where a fix round changed it.

1. **The catalogue is a value that the binary gives** (`PoolSettings::registries`, `Catalogue::new`), not a static list in `ferrobase-js` (plan 1). `ferrobase-js` declares no registry. A Rust package of the server exports its `RegistryDecl` constants, and the binary adds them to the catalogue (the owner's instruction of 2026-12-14: mail and dav call app code through registries). The 3c-1 binary gives `Catalogue::empty()`.
2. **An entry travels in the fields of the registration record** (`name`, `payload`, `spec`), so the table hash and `registration_differs` cover it with no new code (plan 2). A data value is at most 256 KiB of JSON.
3. **The load codes** are `LoadError::Registry` with `unknown_registry`, `registry_conflict` and `registry_value` (plan 3).
4. **Departure: the test registries are three.** `test.greeters`, `test.labels` and a third one, `test.theme` (data, one entry), which test 1 of section 6.6 needs (plan 4).
5. **Registry calls share the half of the places of route calls** (plan 5): at most `registry_calls` (a quarter), and route calls and registry calls together at most `route_calls`. `after` runs keep the other half.
6. **No flag in 3c-1** (plan 6). `registry_calls` and `registry_wait` are pool settings; the flags `--registry-calls` and `--registry-wait-ms` of section 6.4 come with the first consumer.
7. **Entries run one after the other**, in registration order, each with its own wait and limit, on the generation that was current when the consumer called (plan 7).
8. **Departure: `Pool::swapped()` replaces `Pool::generation_changed()`** (plan 8), the watch that cron uses. A consumer reads `registry_data` again after each change.
9. **Departure: `registryCopy` replaces the deep copy of 3b** (plan 9) in sections 6.3 and 6.4. It copies into objects and arrays with no prototype and reads own data properties only: an accessor, a hole of an array, a class instance and a lone surrogate are faults, each with its path (`$`, `$.a`, `$[2]`).
10. **Departure: a wrong result is `Invalid`, not `Failed`** (plan 10). The module makes the wrapper of the result (`{value}` or `{fault}`), copied with own data properties only; Rust reads it again, refuses more than 1 MiB, and checks it with the declaration. `undefined` is `null`. Each fault is `EntryOutcome::Invalid` with the `warn` line `registry_result_invalid`.
11. **Departure: the primitives are module exports, not members of `ctx`** (plan 11). The context is `{ registry, entry, user, db, as }`, frozen; `log`, `kv`, `jobs.enqueue`, `fetch` and the timers are the module exports.
12. **Departure: the log lines and the span** (plan 12). The new line is `registry_busy` (warn); the span is `ferrobase.registry` at `debug`, with `entry` the place of the entry in its registry. Task 4 adds `EntryOutcome::Unavailable`, the code `registry_unavailable` and its `warn` line, for an entry whose place wait ended because the pool is closed or its generation has no thread; only a wait that timed out is `Busy`. Section 10 lists both. The span starts before the wait for a place, so its `duration_us` holds the wait, and an entry with no place has a span too: `outcome` `busy` (reason `server_busy`) or `unavailable` (reason `registry_unavailable`). A result that the declaration refuses ends its span with `outcome` `invalid` (reason `registry_result_invalid`). The `path` and `why` fields of `registry_result_invalid` are cut at 512 bytes and not escaped by the module: the text formatter of the log escapes each field one time. A registry call whose place has no such function entry in its table fails closed with `CallError::UnknownRegistryEntry` (reason `unknown_registry_entry`), not `UnknownJob`.
13. **A test sets the limit of a registry** with `Pool::set_registry_limit_for_tests` (plan 13); `Catalogue::new` refuses a function registry with a limit of zero or above 10 s, and a data registry with a limit that is not zero.
14. **Departure: a consumer fault is an error** (plan 14). A registry that the catalogue has not is `unknown_registry`; a data registry that is called, or a function registry that is read, is the new code `registry_form` (`RegistryError`). A registry of the catalogue with no entry gives an empty list.
15. **Test 7 of section 6.6** (and the final fix pass: `max_entries`) uses `crypto.randomUUID()` in the value, not `Math.random()`, so its outcome is not random (plan 15).
16. **Departure: the members of `Registries` come from a package's own declaration file** (plan 16). `server.d.ts` has `Registries` (empty), `RegistryContext`, `RegistryFunction<I, R>` and `registries`; a Rust package adds its members to `Registries` by interface merging. The types of the test registries are not declared.

*Built as:* (item 9) a fault text is cut by UTF-8 bytes to 256, the path is cut and the reason stays whole, and `registryCopy` skips non-enumerable own keys, as JSON does. (item 3 and `Pool`) `PoolSettings::refusal` refuses `registry_calls == 0`, and the session refusal text names function registry entries.

## 18. Sub-part 3c-2: the rulings, and what the build changed

Date: 2026-12-20. Plan: `docs/plans/2026-12-18-js-3c2-listeners.md`. Each item is a ruling of the plan (the number of the plan is the number of the item). An item that says "Built as" differs from the plan or from sections 7 to 8 above. This part was built on the crate `ferrobase-listen` of mail-1a. The names in `ferrobase-js` are the ones that the build made; section 7 and section 8 keep the names of the design where they are not named here.

1. **The crate and the branch** (plan 1). Built as the plan says. The lane used the worktree `ferrobase-js-3c2` and the branch `js-3c2`.
2. **The name is `<package>.<name>`** (plan 2). Built as the plan says, in `define`, in the ready line (`listeners`), in `server.listeners` and in the bind key. The text of section 8 that uses the short name means the full name.
3. **A JS name takes the `/plain` form only** (plan 3). *Built as:* a JS name that the bundle defines takes `<package>.<name>=<loopback address>:<port>/plain`, and each TLS form of it is `listener_needs_tls`. A JS name that the bundle does not define is `listener_unknown` in each form. The test K6 of mail-1a (`a_js_listener_name_is_unknown`) was changed for this.
4. **The flags** (plan 4). Built as the plan says: `--listen` and one flag for each key `listeners.*` (`--listeners-max-connections`, `--listeners-max-connections-per-address`, `--listeners-calls`, `--listeners-wait-ms`, `--listeners-call-limit-ms`, `--listeners-frame-ms`, `--listeners-buffer-mb`), on `serve`, `dev` and `test-server`.
5. **The automatic binds of `dev` and `test-server`** (plan 5). *Built as:* a JS listener that no value names is bound on `127.0.0.1` with port 0, plain; a value wins. The line `listener_bound` has `source` (`value` or `default`). `test-server` allows `127.0.0.1` only: the client reports the host `127.0.0.1`, and an IPv6-only developer cannot use listeners in `test-server`. `dev` keeps the socket of a name that a new bundle drops (item 25 below). The first start of `dev` still refuses an unknown name.
6. **No `dev --listen <name>=<port>`** (plan 6). Built as the plan says: `dev` takes the value form of `serve`.
7. **The check of the JS names runs after the first pool start** (plan 7). Built as the plan says: `check_binds` checks the Rust names before the database opens, and `check_js_binds` checks the JS names after the first pool start and before the bind. JS listeners start before the Rust packages; a later failed start drops them (their accepts and connections end).
8. **The grant check** (plan 8). Built as the plan says (`check_listeners` at each load, the first and each swap, test R4). The grants of an app package come from its manifest (`row_grants`), as for `fetch` and `sql`; an operator package uses its stored grants. A manifest does not bind any port: the binds stay operator settings.
9. **`listener_definition`** (plan 9). Built as the plan says (at most 16 for each package). The `same_table` check of the pool now compares the `scope` of a registration; before, two registrations that differed only in scope were taken as equal.
10. **The definition crosses in the fields of the registration record** (plan 10). Built as the plan says; the table hash covers it (test R5, which makes two values that differ by construction).
11. **Places** (plan 11). Built as the plan says: listener calls hold at most `listeners.calls`, and route, registry and listener calls together at most `route_calls`.
12. **The clock** (plan 12). Built as the plan says. `ferrobase-data` was already a direct dependency of `ferrobase-listen`.
13. **The bridge** (plan 13). *Built as:* `ferrobase-js` cannot depend on `ferrobase-listen` (a cargo cycle: js, listen, tls, sync, js). So `ferrobase-js` has its own `NextFrame` and its own trait `ListenerOutput`, and the binary adapts the `Writer` of `ferrobase-listen` to `ListenerOutput`, maps the two `NextFrame` enums, and maps `WriteError::Gone` to `OutputGone`. There are two `NextFrame` enums to keep in step. The frame goes to `on_frame` as a `HeldFrame` (the bytes and their share of `listeners.bufferMb`); the server side drops it after it copies the bytes into the JS heap and before the call body runs, so a call that writes never waits on the bytes of its own frame. The trait `ListenerConnection` also has `stop`. The end of a call carries a close reason (`CallFailure`: busy, session ended or call failed).
14. **`ctx.authenticate`** (plan 14). *Built as:* the class T of the throttle is checked before the authenticator runs, as the auth routes do. An address over the limit gets no check of its token and the refusal does not count again. A token that Rust refuses before the check (empty, or more than 4,096 bytes) counts one failure in class T; a peer address that cannot be read is not counted, because it has no key. The identity takes effect from the next call (fail closed): an app that expects `ctx.db` in the call that authenticates gets the old identity, or `unavailable_here`. The identity carries the impersonation mark of the session of its token, and each write of each call of the connection carries it, also after a recheck.
15. **The recheck** (plan 15). *Built as:* the recheck before each call, and before each write, `begin` and commit, is as the plan says. The recheck Fault rule: when the recheck itself fails (a storage fault), that call has no user and the slot keeps the identity; a revoked user keeps the slot until the next good recheck, which then ends it. A storage fault does not sign out a user.
16. **`listener.write`** (plan 16). *Built as:* the write is a side request as the plan says, with the split into 64 KiB pieces. Fact B2 did not hold: a listener call needs `route: Some(RouteChannels::for_listener)` and `seq: Some(CallSeq)`, a new field `TopCall.listener`, a side request `listener.frame` for the frame, `CallError::Floating` for a write that the call did not await, and `Pool::hold_listener`.
17. **The clock of the limits** (plan 17). Built as the plan says: `SystemClock` in `serve` and `dev`, the shifted clock of the harness in `test-server` (fact B4 holds), and the call limit on the real timer.
18. **The Sentry fields** (plan 18). Built as the plan says: `listener`, `connection` and `call` are in `SENTRY_TEXT_FIELDS`. The `call` of an RPC is a text that a client chooses, so the module shows it with control characters replaced and cut at 64 characters, and Sentry cuts it at 256 bytes in a JSON field, not in a tag.
19. **`bind_std`** (plan 19). Built as the plan says.
20. **The cost of a frame** (plan 20). *Built as:* the example `crates/ferrobase-js/examples/listener_frame_cost.rs` ran 1,000 frames of `notes.hello` through `Pool::listener_call`. It was measured on macOS (Apple Silicon), not Linux, because the Linux machine was busy. With `idle_runtimes` 0 the median of one frame was 4.8 ms (4,845 and 4,811 µs in two runs; the 99th percentile 5.6 ms); with `idle_runtimes` 1 it was 81 µs (99th percentile 90 µs). 4.8 ms is more than 2 ms, so the rule applies. Because the settings are made before the bundle loads, the rule cannot read the bundle: `ServerCodeSettings::pool_for(listeners)` gives `idle_runtimes` 1 (`IDLE_RUNTIMES_WITH_LISTENERS`) when `App::can_define_listeners()` is true (a JS package has a `listen` grant) and the operator gave no value (`shared_idle_runtimes_given` is false). A given value, also 0, wins. The test is `idle_runtimes_default_with_listeners`. A Linux number is still open (section 15, risk 1). (Removed by g105: `IDLE_RUNTIMES_WITH_LISTENERS` and this rule are gone; the default of `--shared-idle-runtimes` is 2 for each shared thread, with or without the `listen` grant.)
21. **The five changes of the master spec** (plan 21). Made in `docs/specs/2026-11-30-ferrobase-design.md`: changes 1, 2 and 3 in section 6, "Listeners"; change 5 in the 3c row of section 12. Change 4 was already in that spec after 3c-1.
22. **One listener for all JS names** (plan 22). *Built as:* there is one mail-1a `Listener` in `TlsMode::Plain` for all the bound JS names, with one cap for all of them, as section 8.10 says ("open connections of all listeners"): `listeners.maxConnections` and `listeners.maxConnectionsPerAddress` count all JS listeners together. The handler reads `conn.local()` to find the name. `ListenerCounts` is therefore for all JS names together, and the closes of one name come from `FramedCounts`. The plan text (one `Listener` for each name) is out of date.
23. **The idle and frame limits** (plan 23). Built as the plan says: they run in the framed handler on the `Clock`, and the handler does not set `Conn::read_idle`. *Built as:* `listeners.frameMs` and `listeners.callLimitMs` are at least 1 ms (a value of 0 would cut each frame or call); `listeners.waitMs` can be 0. A test that needs the cut uses the test clocks.
24. **The close reasons** (plan 24). *Built as:* the reasons are `Peer`, `Close`, `Idle`, `FrameSlow`, `FrameTooLarge`, `Swap`, `Stop`, `CallFailed`, `SessionEnded`, `Busy` and `NotDefined`, counted in `FramedCounts`; the refusals of the caps and of class L stay in `ListenerCounts` of mail-1a. The rest of the output after a call (with `close: false` and with `close: true`) has the deadline `frameMs`, as section 8.10 says; a miss is a cut: `FrameSlow` and no reply.

Other changes of the build:

- **The swap** (section 8.9). One watch for each generation (the pool and its code number), made on `Live::replace` (fact B5). A dev restart is a swap: it sends the swap to the JS connections and waits for a busy call at most the smaller of `listeners.callLimitMs` and `SWAP_LIMIT` (15 s, half of the stop limit); then it cuts the rest as a stop (`listeners_cut`), and never as an error. The final stop of `dev` is a stop. In `dev`, a socket whose name the new bundle drops stays bound, closes new connections with no byte, and writes one `listener_not_defined` line. A new name in `dev` starts with the new backend, which binds the defaults, so `dev` writes no `listener_not_bound`. In `serve`, the line `listener_not_bound` is written for a name that the new code adds.
- **`ferrobase build`** has the flag `--runtime-load-limit-ms` (default 5,000), as `serve` has. The test setup of the client gives 60,000 so that a loaded machine does not fail the build.
- **The lock of the data directory** is unlocked before it is closed (a parallel child could hold a copy of the descriptor, and a second session on the same data failed by chance with "data directory is in use").
- **Facts B1 to B6.** B1 to B5 are answered in the plan: B1 holds (the grants are in scope at each load); B2 did not hold (item 16); B3 holds; B4 holds; B5 holds with a new watch on `Live::replace`. B6 is item 20.
