# @ferrobase/client

The TypeScript client of Ferrobase. The main README (`../README.md`) has the full guide. This file lists the parts of the package.

## Exports

| Import | What it holds |
|---|---|
| `@ferrobase/client` | `connect`, `ferrobaseCollection`, `createFerrobaseCollection`, `ferrobaseAggregate`, `newId`, `FerrobaseError`: the connection and the collections of TanStack DB. Also the types of channels (`ChannelHandle`, `ChannelHandlers`, `ChannelMessage`) and `MAX_CHANNEL_MESSAGE_BYTES` (see "Channels: `channel()`" below) |
| `@ferrobase/client/schema` | `defineSchema`, `collection`, the field types and the rule builders: the `schema.ts` of a package. Also `extendUsers`, `userOrManager` and `isUsersExtension`: the `users.ts` of an app (see "Extra fields of users: `extendUsers`" below) |
| `@ferrobase/client/yjs` | `connection.yjs` and `openDocument`: the Yjs documents (see "Yjs documents" below). Needs `yjs` and `y-protocols` |
| `@ferrobase/client/yjs/react` | `useYjsDocument`. Needs React also |
| `@ferrobase/client/filter` | The builder functions of a filter (`and`, `or`, `not`, `eq`, `ne`, `gt`, `gte`, `lt`, `lte`, `isNull`, `inList`) and the field references. Server code uses them for `where` of `db.find` |
| `@ferrobase/client/testing` | `startServer`: starts `ferrobase test-server` for the tests of an app (see "Tests" below) |
| `@ferrobase/client/manifest` | `defineManifest` and the types of a manifest: the `manifest.ts` of a package (see "The manifest" below) |
| `@ferrobase/client/packages` | Pure helpers over the list of the module `ferrobase:packages` (the packages with client code): `navigation`, `helpTopics`, `findHelpTopic`, `findSettingsScreen`, `searchHelpTopics`, `helpLinkTarget`, `fetchHelpValues`, `helpValuesLoader`, `substituteHelpTokens`, `visibleHelpTopics`, `resolveHelpImage`, `translateShortcutGlyphs`, `isApplePlatform`. It also declares the module `ferrobase:packages` (with `slots`, `slot()` and the augmentation points `ClientTypes` and `SlotTypes`) and the module `ferrobase:packages/schemas`. No React and no React Native |
| `@ferrobase/client/react` | `createFerrobaseContext`, `FerrobaseProvider`, `useFerrobase`, `useFerrobaseCollection`, `useCollectionByName`, `usePackage`: the connection of the shell for the code of packages. React is an optional peer; this path needs it |
| `@ferrobase/client/server` | The types of the module `ferrobase:server` (`hooks`, `jobs`, `db`, `can`, `authorize`, `reject`, `log`, `newId`, `routes`, `rpc`, `channels`, `kv`, `cron`, `tokens`, `codes`) for server code. `ferrobase types --app <dir>` writes the declaration file that adds the schemas of the app. Server code does not import this path: it imports `ferrobase:server` |
| `@ferrobase/client/rpc` | The types of server functions: `RpcFunction` (what `rpc.define` returns), `RpcMap` (the map of the functions of a module, which the generated `ferrobase-rpc.ts` uses) and `UnknownRpc` |
| `@ferrobase/client/operator` | `createOperator`: the operator functions of an app, such as packages, backups and settings (see "Operator functions for an app") |

## The manifest

`manifest.ts` of a package default-exports `defineManifest({ ... })`. The main README ("Packages") has each field. One field is for packages from npm:

- `peerSources` is `Record<string, string>`: the key is a key of `peerVersions` (not `ferrobase`), and the value is the npm name of the package that the server can install when the peer is missing. There are at most 256 entries, and a bad one is the error `manifest_peer_sources`. The server looks for a missing peer first in the installed packages, the Rust packages of the binary and the packages of the same command, then in `peerSources`.

```ts
import { defineManifest } from '@ferrobase/client/manifest'

export default defineManifest({
    name: 'crm',
    version: '1.4.0',
    description: 'Customers and deals',
    peerVersions: { ferrobase: '>=0.1 <1', calendar: '^2' },
    peerSources: { calendar: '@acme/ferrobase-calendar' },
})
```

The main README has the section "Packages from npm".

## Extra fields of users: `extendUsers`

`<app>/users.ts` default-exports `extendUsers({ fields, fieldRules })`. It declares the extra fields of the built-in collection `users`. The main README has the full guide in "Extra fields of users".

```ts
import { and, extendUsers, int, text, userOrManager } from '@ferrobase/client/schema'

export default extendUsers({
    fields: { nickname: text(), level: int({ default: 1 }) },
    fieldRules: { nickname: { read: () => and(), write: userOrManager }, level: { read: userOrManager } },
})
```

- **Declare.** `fields` takes `text`, `int`, `real`, `bool`, `date`, `enumOf`, `json` and `file`. `extendUsers` throws an error that names `users.ts` for a `relation` field, a `unique` field, a `search` option, a field that is `required` with no `default`, the name `id` or a built-in field name of `users`, a `fieldRules` key that is not an extra field, and no field.
- **Each extra field needs a read rule.** `extendUsers` throws for a field with no `read`. A read rule `and()` lets each signed-in user read the field, guests too.
- **A field with no write rule: no client can write it.** This is the opposite of a normal collection. A manager and a superuser cannot write it either.
- **`userOrManager(row)`** is the rule "the user of the row, or a manager". It is the read rule of the private built-in fields, and the row update rule of `users` when the app has extra fields. A manager is a user whose role is in `auth.managerRoles`. That setting is empty by default, so with the default only the user of the row passes. A manager can write an extra field of each user, also of a user with an equal or higher role, when the write rule of the field lets managers write. There is no role comparison. When managers must not write the field of another user, give it the write rule `eq(row.id, user.id)`.
- **Generate.** Run `ferrobase migrate generate --app <app> --package app --name <what>`. It writes `<app>/migrations/NNNN_<what>.sql`.
- **The typed handle.** The default export has `users`: a handle of `users` with the built-in fields and the extra fields. Read and write with it, with no `package`: `ferrobaseCollection({ connection, collection: appUsers.users })`. A write that changes a built-in field is refused with `rule_denied`.
- **`exists` cannot read extra fields.** `ferrobaseTables.users` stays the built-in definition.
- A `file` field with `public: true` lets anyone who has the file id read the file with no sign-in, whatever the read rule of the field.
- `isUsersExtension(value)` is true only for a result of `extendUsers`. The server uses it to check the default export of `users.ts`.

## Errors

A failed write, and a failed subscription, give a `FerrobaseError`:

- `code`: the error code. The codes that server code can cause are `rejected` (a hook refused the write with `reject`), `server_error` (a hook threw, ran out of memory, or the server could not do the write; the message has no detail), `hook_timeout` and `server_busy`. Server code also throws `limit_exceeded` (a call has too many timers, fetches or body streams open); a route turns it into a 500, and it never reaches a client of the sync connection.
- `reason`: the code of the app. For `rejected` it is the first argument of `reject(code, message, { field })`. For `hook_timeout` it is the name of the limit that the hook passed (`record`, `commit`, `transaction`, `guard`, `hook_wall`, ...).
- `field`: the name of the field at fault, when one field is. A form can put the error on that field. `invalid_row` and a unique index (`conflict`) also set it when one field is at fault.

```ts
try {
    await tx.isPersisted.promise
} catch (error) {
    if (error instanceof FerrobaseError && error.code === 'rejected') {
        showFieldError(error.field, error.reason)
    }
}
```

A write with no queue is sent again, with its key, after `server_busy` and after `write_conflict` (a row that a guard read changed in each attempt of the server, so the server did not run the write): 5 times in a row at most, after 1, 2, 4, 8 and 16 s. After that the app gets the error. After `rate_limited` it is sent again every 1 s, and after `read_only` after 2 s or at the next `ready`, until its wait limit (60 s). A write of the offline queue has its own waits: the part "The answers of the server" of the main README has the full table. It does not send a write again after `server_error`, `hook_timeout` or `rejected`: the same write would give the same answer. The hook limits count CPU time, so a write that passed a limit passes it again.

## The token storage of `createAuth`

`storage` and `plainStorage` are a `TokenStorage`: `get(key)` and `set(key, value)`, where `set(key, null)` removes the key.

- The client runs the calls of one key in order, so your store does not have to. A `get` that started before a `set` gives the old value.
- Each call has the time limit `storageTimeoutMs` (default 10 s), from the time it starts. Then it fails with `storage`, and the next call of the key starts.
- No call fails only because it waited. Behind `n` calls that hang, a call starts after at most `n` times `storageTimeoutMs`.
- A sign-out that cannot read the refresh token sends nothing: `(await result.server).error.code` is `storage`, and the session stays on the server until it ends.
- While `storage` does not have the last value that the client asked it to keep, the client reads that value and not the old one of the store. An old refresh token can end the session. This is for `storage` only, not for `plainStorage`.
- A sign-in that `storage` refuses leaves no token and signs out.

## The refresh of `createAuth`

The client gets a new access token with `POST /api/auth/refresh`. One refresh runs at a time (on web, across the tabs, with the Web Lock `REFRESH_LOCK`). On web, the requests of a sign-in and of a sign-out run under the same lock, as they change the refresh cookie.

- **Timeout.** The client waits at most `REFRESH_TIMEOUT_MS` (25 s) for the answer, or `requestTimeoutMs` when that is shorter.
- **One retry.** When the answer is lost or late, the client sends the request one time more, after the first one ended.
- **Backoff.** When both requests fail because of the network, the next request waits 5 s, then 15 s, 45 s, and 60 s for each later failure, each ±20 %. A call in that time sends nothing and rejects with a `TypeError`, as `fetch` does. A successful refresh or a sign-in resets the wait.
- **Renew now: `auth.renewNow()`.** It ends the wait and renews, as `accessToken()` does. Call it from a "Try again" button. Within `RENEW_NOW_GAP_MS` (5 s) of the last failed refresh it first waits for the rest of that time, so a loop of calls does not use up the lost answers that the server permits. The count of failed refreshes stays: when this one fails too, the next wait is the longer one. A second `start()` after a start that failed offline ends the wait in the same way. When `reconnectNow()` of the attached connection throws, `renewNow()` reports the error with `reportError` and renews. On web, the client calls it at the `online` event and when the page becomes visible. React Native has neither event: call `auth.renewNow()` when `AppState` becomes `active`, and when NetInfo reports a connection.
- **`refresh_superseded`.** The server got a token that is behind a newer one. The session lives. With a stored token, the client reads `storage` again and sends a newer token one time. Else the call rejects with a `TypeError`, the state stays `signedIn`, and a later call sends the newer token or cookie. A sign-out after `refresh_superseded` with no live access token: when this process wrote the refresh token of its session, it sends R4 with that token, which ends the session; `signOutAll()` then reports `refresh_superseded`, as the other sessions of the user did not end and no API token was revoked (also with `apiTokens: true`). The stored token can be of another process, also of another user: R4 never goes with it. With no token of its own (for example, a process that was not started), the sign-out sends nothing more and reports `refresh_superseded`. On web, it sends R3 one time more with the cookie; when that answer is also `refresh_superseded`, it sends nothing more and reports `refresh_superseded`.
- **The grace time.** The server setting `auth.refreshGraceSeconds` (default 60) must be at least 2 × the timeout + 10 s. With a lower value, a slow network can sign the user out.
- **Lost answers.** The server permits only some uses of one refresh token. How many lost answers in a row recover depends on the channel and on the time between the requests. A body token (native) recovers from 3 to 7. A cookie (web) recovers from 3 to 23. The low number is for requests that are one grace time or more apart. The high number needs each new pair to get all its repeats inside its grace time. The use after the last one that can recover ends the session: at the low number the 5th use of the token, at the high number the 9th use of a body token and the 25th of a cookie. A request that does not reach the server does not count.
- **A sign-out** ends the session with any refresh token of it, also an old one. With a known user, the store can hold the token of another process, also of another user: R4 then carries only the refresh token that this process wrote for its session, or the token of an R3 answer of the same user, and a bearer ends its own session. With no known user (a process that was not started, with no `lastUserId`), the stored token is the only credential: `signOut()` sends it in R4, and `signOutAll()` sends R3 with it and then R5.
- **A late close of a socket.** A close of an old socket, or of an old session, never signs out the current session. The connection connects again with the current session.

**A sign-in and the lock (web).** A sign-in does not wait behind a refresh or a sign-out that hangs.

- Each sign-in (`signIn`, `adoptSession`, `acceptInvite`, `setup`, `verifyMfa`, `confirmMfaEnrol` with a pending step, `verifyOtp`, and `finishProvider` of a sign-in) aborts the refresh or sign-out of each tab of the origin that holds the lock or waits for it. It tells the other tabs on the BroadcastChannel `YIELD_CHANNEL`. The message has its post time (`Date.now()`) and no token and no user id. A message that comes late aborts only the requests that started at or before its post. When the system clock changes between the start of a request and the post, the request can stay. A request that holds the lock stops at the steal. A request that waits for the lock runs after the sign-in: a sign-out then ends the new session.
- When the lock is not free after at most `SIGN_IN_STEAL_MS` (2 s), the sign-in takes the lock from its holder. A tab that does not give way is frozen, or does not read the channel. A request of the client whose lock was taken stops when its tab runs again, and gives way.
- `auth.signInWaiting` is true while a sign-in waits for the lock, and `subscribe` reports each change. The sign-in first asks for the lock only if it is free (`ifAvailable`). When the lock is free, `signInWaiting` stays false. Show it on the sign-in button.
- A refresh that gives way rejects with a `TypeError`, as `fetch` does. It starts no wait, and the next call sends a refresh at once.
- A sign-out that gives way gives `(await result.server).error.code === 'aborted'`, with `serverEnded: false`. The local sign-out already ended. The session can still be live on the server.
- A plain sign-out never aborts another request. A sign-out never aborts a `signOutAll()`: a sign-out behind the held `signOutAll()` of another tab is sent when that one ends.
- A `signOutAll()` aborts the plain sign-out of each tab of the origin that holds the lock or waits for it: that sign-out would end the session that `signOutAll()` needs. It tells the other tabs with a `yield-sign-out` message on `YIELD_CHANNEL`, with the same time rule as above. Then it sends its own request, which also ends that session, and the plain sign-out gives `aborted`. It aborts no refresh and no other `signOutAll()`, and it takes the lock from no holder. When the server ended the session first (limit B), or a queued sign-out ran before its tab got the message, the request of `signOutAll()` fails and `(await result.server).serverEnded` is false: show it in the app. A new sign-in and a second `signOutAll()` end every session.
- In React Native and in Node, the refresh token is in the client's own store: a sign-in runs at once, and tells no tab.

**Known limits.**

- **A. A holder that does not give way.** A tab can hold the lock and not abort its request: a page that the browser stops fully, or a script that holds `REFRESH_LOCK` outside the client. (A page that Chromium freezes through DevTools still gets the message of the channel, and gives way.) The sign-in takes the lock after 2 s, but the request of that tab is already on the network. The browser keeps the cookie of its late answer: Chromium sets the refresh cookie of the session before again (e2e/auth-yield.spec.ts). Then the next refresh of each tab gives that session, of the same user, until the next sign-in. The session of the new sign-in stays live on the server until its idle end: no cookie of this browser has it. A session of another user is caught at that refresh (`user_changed`). Chrome's energy saver does not freeze a page that holds a Web Lock.
- **B. A request that is on its way.** An abort does not stop a request that already reached the server. A sign-out that gave way can still end the session on the server. When it ends the session of the new sign-in, the server closes its socket (4003), and the app shows the sign-in again.
- **C. The order on the network.** The client sends the request of the sign-in only after the aborted request failed. The browser can still send both on the network in the other order.
- **D. A sign-out that gives way during its refresh.** A `signOutAll()` can abort a plain sign-out while its R3 is on its way. The server can then have a newer refresh token than the cookie. The R3 of `signOutAll()` then gets `refresh_superseded`: with a live access token, R5 goes with it; with none, `(await result.server).serverEnded` is false with `refresh_superseded`, and the other sessions stay live.

## Server functions: `call()`

`connection.call(name, args)` calls a function that a package defines with `rpc.define` (or a function of a Rust package) and resolves with its result. The main README has the server side ("The exports of `ferrobase:server`" and "Calls of server functions").

```ts
import { connect } from '@ferrobase/client'
import type { Rpc } from '../ferrobase-rpc.ts'

const connection = connect<Rpc>({ url, token })
const { id } = await connection.call('notes.add', { title: 'Milk' })
```

- **Types.** `ferrobase types` writes `packages/<p>/ferrobase-rpc.ts` with the type `Rpc` (see "Types of the server code" in the main README). `connect<Rpc>()` then checks the name, the arguments and the result of each call. With no type argument, any name is allowed, and the arguments and the result are `unknown`. The types are a help: the server does not check the arguments against them.
- **Errors.** A function that fails rejects the call with a `FerrobaseError`: its `code` is the code of the function (`rejected` with its `reason` and `field`, `rule_denied`, `out_of_memory`, `server_error` and others) or a refusal of the server (`unknown_function`, `too_many_calls`, `insufficient_scope` for an API token with no `read` scope, or no `write` scope for a `write` function, `server_busy`, `timeout`, `result_too_large`, `session_ended`). `error.seq` has the commit sequence of a write that stayed committed before the failure.
- **`offline`.** A call is not queued. With no open socket, `call()` rejects at once with `offline`. A call whose frame did not go out before the socket ended, or before its wait passed, also rejects with `offline`.
- **`unknown_outcome`.** When the socket ends after the frame went out, or when no answer comes within the wait, the function may have run. The call rejects with `unknown_outcome`. The client never sends a call again, also after it connects again. A function that must be safe to repeat takes its own key in `args`.
- **At most once.** A call has no key and the server does not store it, unlike a `write`. A call runs at most one time.
- **The wait.** A call waits in the send queue for the rate of the server, as a `write` does. Its wait, from the call to the answer, is at most `CALL_WAIT_MS`: the `ready.limits.callLimitMs` of the server plus 5 s. The client exports `callWaitMs(limits)` and the margin `CALL_WAIT_MS_MARGIN` (5 000), because the wait depends on the limits of the last `ready`.
- **Order.** When `call()` resolves with a write, the live queries of the connection already have the changes of that write.

## Channels: `channel()`

`connection.channel(name, key, handlers)` subscribes to a channel that a package defines with `channels.define` (or a channel of a Rust package). A channel sends messages between its subscribers. The server does not store them. The main README has the server side ("Channels").

```ts
const cursors = connection.channel('boards.cursors', boardId, {
    onMessage: ({ data, from, at }) => showCursor(from, data),
    onReady: () => {},
    onGap: (dropped) => {},
    onPublishError: (error) => {},
    onClose: (error) => {},
})
await cursors.publish({ x, y })
cursors.close()
```

- **The name and the key.** `name` is `<package>.<name>`. With a `key`, the client subscribes to `<name>:<key>`. With `null`, it subscribes to the name alone. A channel with a row rule needs a row id as the key.
- **`onReady`.** The server took the subscription. It runs again after each reconnect, when the server took the new subscription. `publish` works only when the subscription is live.
- **`onMessage`** gets `{ data, from, at }`. `from` is the user id of the sender, or `null` for server code. `at` is the clock of the server, in ms. A client does not get its own publish back. The other connections of the same user get it.
- **`onGap`** gets the number of messages that the server dropped because the queue of the connection was full. It comes before the next message.
- **`onClose`** runs one time, and then the handle is closed. The server refused the subscription (`unknown_channel`, `invalid_channel_key`, `too_many_channels`, `not_allowed`, `insufficient_scope`, `id_in_use`), or the server ended it with `chclosed`: `not_allowed` (the row rule no longer passes), `not_found` (the row was deleted), `server_busy` or `storage` (the server could not check the rule again after a commit), `channel_changed` (a deploy or the stop of a Rust package took the channel away or changed its definition; also the refusal of a subscription whose function rule still ran). To subscribe again, call `channel()` again. A `close()` of the connection gives `closed`. A `channel()` on a connection that is closed gives `offline`.
- **Reconnect.** A reconnect does not replay messages. At each `ready`, the client sends a new `chsub`, with a new id, for each handle that is not closed. The messages that the server sent while the socket was down are lost.
- **The rate.** The `chsub` and each `chpub` wait in the send queue for the rate of the server, as a `sub` does. A `chsub` that the server refuses with `rate_limited` goes again after 1 s. `close()` sends `chunsub` at once: it takes no token of the rate.
- **`publish(data)`** resolves when the frame goes out. The server sends no answer to a publish that it accepts, so a promise cannot wait for the server. It rejects at once, with no frame, for these faults of the client:
  - `not_subscribed`: the handle is closed.
  - `offline`: the subscription is not live on a ready socket (before `onReady`, or while the socket is down). A socket that closes before the frame goes out also gives `offline`.
  - `message_too_large`: the JSON text of `data` has more than `MAX_CHANNEL_MESSAGE_BYTES` (65 536) bytes, the bound of each channel.
  - `frame_too_large`: the frame is larger than the server takes.
  - `invalid_message`: `data` is not JSON (a `BigInt`, a cycle).
- **`onPublishError`.** The server refuses a publish with an `error` frame that has the id of the subscription and no tie to one `publish` call. These codes go to `onPublishError`, and the subscription stays live: `rate_limited` (the publish rate of the subscription, or the message rate of the connection), `message_too_large` (a channel with a smaller `maxBytes`), `not_allowed` (the `publish` rule refused) and `insufficient_scope` (an API token with no `write` scope). Any other code with that id ends the subscription (`onClose`).
- **`close()`** sends `chunsub` and ends the handle. No handler runs after it, and a publish that still waits in the send queue rejects with `not_subscribed`.

## Change signals: `watch()`

`connection.watch(collections, handlers)` tells the app that a commit changed one of the collections. A signal has no row data. Use it to run a query again, such as a report. It returns a function that ends the watch. The main README has the server side ("Change signals").

```ts
const stop = connection.watch(['reports/reports', 'crm/contacts'], {
    onChange: (collections) => runReport(),
    onRefused: (refused) => {},
    onError: (error) => {},
})
stop()
```

- **The names.** A name is `<package>/<collection>`. A watch has 1 to 64 names, and takes one place of the 100 subscriptions of a connection.
- **`onChange`** gets the watched names that had a commit in the last window of the server (250 ms). It also runs for a write to a row that the user cannot read. It also gets every accepted name one time after a reconnect, and at the first answer of a watch that was made while the socket was down or that the message rate refused. A commit in such a gap gives no signal, and the server does not replay signals.
- **`onRefused`** gets the names that the server does not watch: `unknown_collection`, `not_allowed` (the collection has no read rule) or `forbidden` (the read rule reads no row field and refuses the user). The other names stay watched. It runs again after each reconnect.
- **`onError`** runs one time, and then the watch is ended: `too_many_subscriptions`, `insufficient_scope` (an API token with no `read` scope) or `invalid_message` (0 or more than 64 names). A `close()` of the connection gives `closed`. A `watch()` on a connection that is closed gives `offline`.
- **The end.** The returned function sends `unwatch`, which takes no token of the rate. No handler runs after it.

This client speaks protocol 9. A server of protocol 8 refuses it, and a server of protocol 9 refuses a client of protocol 8.

## Long ordered lists

A live query with `orderBy` and `limit` can have a `limit` above 1000, and an infinite list (`useLiveInfiniteQuery`) can grow to any length. One server window holds at most 1000 rows, so the collection serves a longer list from a chain of windows, each after the end of the one before. It answers each next page and each repair after a live change from the windows that it holds, and adds a window only for the rows that they lack. A new window asks for as many rows as the chain holds, or more when more are needed, up to 1000. So a list of R rows takes about R / 1000 + 6 of the 100 subscriptions of the connection. The main README ("Ordered and limited queries") has the details.

**Known limits.**

- **A page that ends on null, with nulls first** (TanStack DB's default). TanStack DB then reads the whole collection, which fails with `too_many_rows` past 10 000 rows. Order with `{ nulls: 'last' }`, or filter out the null rows.
- **A large tie.** More than 10 000 rows with one value of the first order field (a null included, with nulls last) fail with `too_many_rows`.
- **The subscription limit.** One list holds at most about 90,000 loaded rows, and fewer when the connection has other subscriptions. Past that, a load fails with `too_many_subscriptions`.

## Connect now: `reconnectNow`

After a close or a failed attempt, the connection waits before the next one (`RECONNECT_DELAYS_MS`: 250 ms up to 10 s, each ±20 %). `connection.reconnectNow()` ends that wait and connects now. Call it from a "Try again" button.

- One call ends the reconnect wait, and the refresh wait of an `Auth` when the connection needs a new access token (see "Renew now" above). `connection.reconnectNow()` does it through its token request, and `auth.renewNow()` calls `reconnectNow()` of the attached connection. A token function gets the reason `now`. When the access token is still valid, the connection uses it, and the refresh wait stays.
- An `Auth` has one attached connection: the last one that it was given. With more than one connection, call `reconnectNow()` of each. `auth.renewNow()` ends the wait of the attached one only.
- It does nothing while the socket is open or connecting, after `close()` or `signOut()`, after a close 4005 (`stale`), and after each other stop for good.
- Within `RECONNECT_NOW_GAP_MS` (1 s) of the start of the last attempt, it connects at the end of that time, or at the time of the back-off when that is sooner. So a loop of calls makes at most one attempt in each second.
- The count of failed attempts stays: when this one fails too, the next wait is the longer one.
- `connect()` throws a `TypeError` when `url` does not start with `ws://` or `wss://`.
- When `new WebSocket` throws a `SyntaxError` or a `SecurityError` (a bad URL, or `ws:` from an `https:` page), the connection stops for good with an `invalid_url` error.
- When it throws another error, or `webSocketFactory` throws, the attempt failed: the connection reports an `offline` error (`onProtocolError`, else `reportError`) and waits for the next attempt. `connect()` and `reconnectNow()` do not throw it.
- On web, the connection calls it at the `online` event and when the page becomes visible. React Native has neither event: call `connection.reconnectNow()` when `AppState` becomes `active`, and when NetInfo reports a connection.

## A stale client: `onStale`

The server changes when an operator installs, upgrades, downgrades or uninstalls a package, and at a `SIGHUP` that changes the app. The client sends `schemaVersion`, `build` and `platform` in `hello`. When they are not the current ones, the server closes the socket with 4005. The client then:

- Fails each pending request with `generation_changed`.
- Gets the connection status `stale`. It does not connect again.
- Calls `options.onStale` one time.

A write with no queue that was sent and has no answer may have run. The client keeps its key and operations in `sessionStorage`, and the next page sends it again with the same key: the server answers from its record and does not run it twice. A queue keeps such a write in its own storage.

The kept writes are for one user at one server:

- A write is kept for the user of the `ready` that it went out under. A client sends only the kept writes of its own user, at its first `ready`.
- One connection has one user. When the `ready` after a reconnect names another user (a token function can do that), the connection stops with `other_user` before it sends a frame. A sent write ends with `unknown_outcome`, a write that was not sent ends with `other_user`, and a kept write stays for its user. The Yjs documents in memory of the user before go, also recoverable work, and `connection.yjs.open` throws `other_user`. Call `connect` again for the new user. An impersonation that starts or ends is not this case.
- A write of an impersonation session is not kept. It ends with `unknown_outcome`. An impersonation session sends no kept write.
- A kept write leaves the storage when the server answers or refuses it, or when its key is too old. A `close()`, a sign-in of another user and a stop of the connection keep it. A close 4005, an answer and an old key change only the entry of that user and server (but see the sweep of old entries below).
- The client sets no limit on the number of users. The limit is the quota of `sessionStorage`.

**Account delete.** The server gives each user a random tag. The tag is not made from the user id, and it is the same for each sign-in of that user. Each session answer and each `ready` gives it (`userTag`), and each kept write is filed by it, also on a connection with a token function. `deleteAccount` removes the kept writes of the user in its tab, and adds a delete mark with the tag to the plain store. Each other open tab removes the kept writes of that tag at once, at the `storage` event of the mark. No kept write of another user goes.

- A mark lives until the next start (`auth.start()`) of a tab of that origin. That tab removes the kept writes of each mark, and then the marks. Then no store holds the tag.
- A tab that had no `Auth` yet at the delete, and that reads after another tab removed the mark, does not see the delete. This is usual after a browser restart that restores the tabs: one tab starts first. Such a tab keeps the kept writes of the deleted user in its `sessionStorage`. They are never sent: no `ready` gives that tag again.
- The first `ready` of a connection with no queue removes each entry of its server whose writes are all too old to send, of any user. Thus such an entry lives at most the write-key retention of the server (default 7 days), then until the next `ready` in its tab.
- A `ready` of an impersonation session removes no entry. The next `ready` of the user in the connection removes the old entries, and reports the old writes of that user.
- A tab with no `Auth` does not read the marks.
- A `plainStorage` of your own gives no `storage` event. There, only a tab that starts before each other tab start removes the writes. This gap is on the web only: native has no `sessionStorage`, so it keeps no such writes.
- The tag identifies the account. Do not log it.

Two rare cases can give `unknown_outcome` for a write that the server has: two connections keep and send one key, or the storage refuses the removal of an answered key. The next send after the key is too old reports it. No write is lost or stored two times.

**Web.** With no `onStale`, the page reloads one time for each build. The key `ferrobase:reloaded-for` of `sessionStorage` holds the build, so an HTML answer from a cache cannot make a loop. A `ready` that proves the page current (the page sent its build or its schema version, and the server accepted it) removes the key, so a later change of the server reloads the page again. The build id is the content of `<meta name="ferrobase-build">`, which the server writes into each HTML answer.

**Native.** Pass `build: running.updateId` and `platform` to `connect`, and an `onStale` that calls `checkAfterStale()`. The server releases a new update with the operation, so the check finds it and reloads the app. When the update that the server names failed on this device (the launcher rolled it back), no update can help: the state is `refused` with `reason: 'bad_update'` and `stale: true`, and the app shows "wait" until the operator runs `ferrobase ota rollback` or publishes a new release. A later check keeps that state while the server still names the refused update. The stale connection does not connect again: when a check gives `current` (after the rollback) or `staged`, the app reloads or calls `connect` again:

```ts
import { connect } from '@ferrobase/client'
import { checkAfterStale, running } from '@ferrobase/client/updates'

const connection = connect({
    url,
    userId,
    build: running.updateId,
    platform: Platform.OS === 'ios' ? 'ios' : 'android',
    onStale: () => {
        void checkAfterStale()
    },
})
```

An update id that the store does not know (the embedded bundle of a store binary) is not stale.

## Yjs documents: `@ferrobase/client/yjs`

The value of a `yjs` field in a row is a document id. Import `@ferrobase/client/yjs` to open the document. The main README ("Collaborative documents") has the server side.

```ts
import '@ferrobase/client/yjs'
import { Awareness } from 'y-protocols/awareness'
import * as Y from 'yjs'

const doc = new Y.Doc()
const provider = connection.yjs.open(row.body, doc, { awareness: new Awareness(doc) })

await provider.synced
provider.status    // 'loading' | 'synced' | 'offline' | 'readOnly' | 'refused' | 'closed'
provider.reason    // 'reopen' | 'too_large' | null
provider.pending   // local updates with no ack
provider.on('status', (status, reason) => {})
provider.on('closed', (error) => {})
provider.close()
```

- **Peer dependencies.** `yjs` 13.6.33 and `y-protocols` 1.0.6. Only an app that imports this path needs them. An app must import it at run time, not only its types. `openDocument(connection, id, doc, options)` is the same as `connection.yjs.open`.
- **One provider for each document.** A second `open` of an open document throws `id_in_use`.
- **Status.** `readOnly` with `reason` `reopen`: the server refused an update; close the provider and open the document again. `too_large`: the local changes are larger than one transfer. They stay in the doc and in the local store.
- **Offline.** With a `queue` on the connection, the provider keeps the state in the local store (IndexedDB or SQLite) and shows it offline. With no queue, documents are kept in memory only.

### `useYjsDocument`

`@ferrobase/client/yjs/react` has the React hook. It needs `react` and a `FerrobaseProvider`. `@ferrobase/client/yjs` needs no React.

```ts
import { useYjsDocument } from '@ferrobase/client/yjs/react'

const { doc, status, reason, error } = useYjsDocument(row.body)   // null opens nothing
```

One component at a time can use it for a document.

### Recoverable work

```ts
const lost = await connection.yjs.recoverable()   // [{ id, state, kind: 'gone' | 'refused' }]
await connection.yjs.discard(lost[0].id)
```

- `gone`: the server holds no such document. `refused`: the server refused an update for good (`invalid_update`, `protected_key` or `document_too_large`).
- The entry holds the only copy of the local state. `discard` deletes it.

### A document that is refused for good

The server can refuse an update with `invalid_update` (see "The limits of Yjs documents" in the main README), `protected_key` or `document_too_large`. The update can be honest. Then:

1. The provider sends nothing more of the document, also after a reload of the app (a mark in the local store; with no `queue`, the mark and the work are lost at a reload).
2. It keeps the doc and each later edit as recoverable work.
3. Its status is `refused`.

Before the discard, an `open` with the same doc gives the status `refused`. After `discard`, an `open` with that doc throws `refused_state`: open the document with a new `Y.Doc`.

**Export or merge before you discard.** To merge, read the content of the exported state and make **new edits** with it in the new doc. Do not apply the refused state to the new doc with `Y.applyUpdate`: it holds the same items, and the server refuses them again.

### Limits of the local store

- The store has no limit on the number or the size of the documents.
- A change of the user of the connection, or a sign-out, deletes the documents of the earlier user, also recoverable work. There is no notice.
- Each save writes the whole state, so the bytes of a save grow with the document.
- A second tab that has the document open does not learn of a refusal.

## Packages with client code

The main README ("Packages: client code") has the full guide. In short:

```tsx
// app/_layout.tsx of the shell: one value for each user and each connection.
import { createFerrobaseContext, FerrobaseProvider } from '@ferrobase/client/react'

const value = createFerrobaseContext(connection, userId)
// <FerrobaseProvider value={value}>…</FerrobaseProvider>
```

```tsx
// A route of the package `notes`.
import { useFerrobaseCollection } from '@ferrobase/client/react'
import schema from '../schema.ts'

const notes = useFerrobaseCollection({ package: 'notes', collection: schema.notes })
```

- `useFerrobase()` outside a provider throws `FerrobaseError` with the code `ferrobase_provider_missing`.
- With no `package`, `useFerrobaseCollection` gives a core collection. `package: 'ferrobase'` throws `invalid_request`. `core` is a package name like any other.
- The core collections are `users`, `user_groups`, `group_members` and `app_passwords`.
- The core collections `user_groups` (`name`, `description`) and `group_members` (`group_id`, `user`) are in `ferrobaseSchema`. A user who is not a guest reads them. A user whose role is in `auth.managerRoles` writes them (the default of that setting is empty, so no user writes them). A `name` of 0 or more than 100 characters is `invalid_row`; a name that exists is `conflict`. They are not named `groups` and `group` because those are SQLite keywords. A package relates to them with `relation('user_groups', …)` and tests membership with `exists(ferrobaseTables.group_members, (m) => and(eq(m.group_id, row.group_id), eq(m.user, user.id)))`. See "Core collections: user groups" in the main README.
- `app_passwords` holds the metadata of the app passwords of the signed-in user (`name`, `scopes`, `created`, `last_used`). The user reads and deletes the own rows; a delete revokes the app password at once. No client creates or updates a row: `POST /api/auth/app-passwords` makes one and shows its password one time.
- A new `Connection` (a reconnect with a new object, a reload after 4005) needs a new value from `createFerrobaseContext`.
- A collection whose address is data: give the schemas to the value, then call `useCollectionByName('<package>/<collection>')`, or `useCollectionByName('<collection>')` for a core collection. An unknown address gives `undefined`. The rules of the collection decide the access, as for `useFerrobaseCollection`. See "Collections by name" in the main README.

```tsx
import schemas from 'ferrobase:packages/schemas'

const value = createFerrobaseContext(connection, userId, { schemas })
// An app with `users.ts` also gives `builtins: { ...ferrobaseSchema.collections, users: appUsers.users }`.
```

- Client slots: `slot('<package>.<name>')` of `ferrobase:packages` gives the entries of a slot, each with a lazy `load()`. See "Client slots" in the main README.
- `fetchHelpValues(baseUrl, auth)` reads `GET /api/packages/help-values`. With no token, an error status or a network error, `helpValuesLoader` gives empty values and asks again after `retry()`.
- `translateShortcutGlyphs(markdown, apple)` changes `⌘`, `⇧` and `⌥` to `Ctrl+`, `Shift+` and `Alt+` outside code when `apple` is false.

## Server code: routes, globals, KV, cron, tests

The module `ferrobase:server` has more than hooks and jobs. This part lists routes, the web globals, `fetch`, the key-value store, cron and the test harness. The limits are flags of `ferrobase serve`, `ferrobase dev` and `ferrobase test-server` (the main README, "Limits and their flags").

### Routes

`routes.get`, `routes.post`, `routes.put`, `routes.patch` and `routes.delete` register a route below `/api/<package>`. They work only while the entry module loads. A route is a function `(request, ctx) => Response`. A route that answers with anything else gives a 500.

```ts
import { routes } from 'ferrobase:server'

routes.get('/notes/:id/title', async (_request, ctx) => {
    const note = await ctx.db.get('notes/notes', ctx.params.id)
    return note === null ? new Response(null, { status: 404 }) : Response.json({ title: note.title })
})
```

- A route needs a signed-in user. `{ public: true }` lets a request with no `Authorization` header in: `ctx.user` is then `null`, and `ctx.db` throws `unavailable_here`. Use `ctx.admin.db` in a public route. A public route that gets a bearer checks it, and a bad bearer is a 401.
- `ctx.params` has the value of each `:name` and `*name` of the path. A `GET` route also serves `HEAD`. A method with no route on a known path gives 405 with `Allow`.
- **The types `Request` and `Response`.** `@ferrobase/client/server` does not declare them. It uses the classes of the TypeScript library of the app, so the `tsconfig.json` of the app must have `"lib": ["DOM"]` (the example has it). An app with no DOM library declares both classes itself.
- A body that a route reads whole (`json()`, `text()`, `arrayBuffer()`) can have 1 MiB (`--route-body-limit-mb`). A larger body gets 413 (`too_large`). A route that registers `{ stream: true }` reads `request.body` as a stream of chunks of at most 64 KiB, up to 1 GiB (`--route-stream-limit-mb`). Its call can run 10 min (`--route-stream-limit-ms`). The call holds its place while the body arrives. Thus at most 16 `stream` calls run at one time (`--route-stream-calls`, and at most one less than the route cap). When the route cap is 1, the stream cap is 1, and a held `stream` call takes the only route place. While the route cap is above 1, a package whose `routeMemoryMb` gives a call more places than the stream cap gets 503 at once for each call of its stream routes (the start writes the `warn` line `stream_routes_unservable`: this line is the sure signal. `ferrobase config show` writes a note only when the call is refused both at the loaded size 0 and at `loadedMemoryMaxMb`, so with the defaults of an org of a shard it writes none). After 30 s, a body that sent less than 16 KiB for each second in the last 30 s is too slow. Keep a limit of the app on held uploads below the stream cap.
- A body that is too slow before the route sends its head gets 408 (`request_timeout`). The server cuts the JS of the call from outside and frees its place, so the route cannot rely on `catch` or `finally`. The 408 has no `seq` and no `Ferrobase-Seq`, also when the route wrote before the cut. The writes of the route before the cut stay. Thus the app must not think that the upload wrote nothing: it gets the writes through sync. To send the upload again, make the route safe to run again (for example, give each upload a key, and let the route skip a key that it has).
- A body that is too slow after the route sent its head gets no 408. The next read of the body throws. The call holds its place until the route returns or `--route-stream-limit-ms` passes.
- By default, routes use at most half of the places of the shared threads (`--route-calls` changes this). A request that waits more than `--route-wait-ms` for a place gets 503 (`server_busy`, with `Retry-After`).
- An error has the body `{"error": {"code", "message", "field"?, "reason"?, "retryAfter"?, "seq"?}}`. `reject` gives 400, a token that is not valid gives 401, and any other throw gives 500 `server_error` with a fixed message. A route that runs out of memory gives 500 `out_of_memory`. The log has the full error. `seq` is the commit sequence of the last write of the call, when the route wrote before it failed: that write stayed. It is the same rule as `error.seq` of a call of a function. Each answer of a route that wrote, its own `Response` of any status and an error answer, has the header `Ferrobase-Seq`: the seq of the last commit before the head (a commit after the head, in a stream, may not be in it). The server drops a header of that name that the route sets. A call with no signed-in caller (a public route with no bearer) gets no seq, in no header and in no body. When the route sets `Access-Control-Allow-Origin`, the server adds `Ferrobase-Seq` to `Access-Control-Expose-Headers`, after the names of the route's own list.
- A route answer gets `X-Content-Type-Options: nosniff`, and `Cache-Control: no-store` when the `Response` has no `Cache-Control`. The server sends no CORS header.
- A private route takes the caller from the bearer of 1c: a session token or an API token. A bearer that is not valid gets 401. An API token needs the scope `read` for `GET` and `HEAD`, and the scopes `read` and `write` for each other method, because each answer carries data (403 `insufficient_scope`). Its `ctx.db` refuses a read without the scope `read` and a write without the scope `write`. The table of each entry point is "The scopes of an API token" in the main README (`../README.md`). A request with a bearer over plain HTTP from a peer that is not loopback and not in `--lan` gets 403 `insecure_transport`. Each route request, public or private, counts in a rate limit of its own (class R of the throttle of 1c): 3,000 requests in 5 minutes for one client address (an IPv6 address counts by its /64). Past it, the answer is 429 with `Retry-After`. Sign-in and refresh of 1c have another budget (600 in 5 minutes), so route traffic never stops a sign-in. A sender that comes from few addresses and sends more than about 10 requests a second on average gets 429.
- A public route refuses each `Authorization` header that is not a `Bearer` (401, before the route runs), so a sender that uses HTTP Basic cannot call it. The route never sees the header `Authorization` or `Cookie`.
- `ctx.client` is the client address of the request, `{ address, network }` (frozen), or `null` for a request or a socket with no peer address (mostly in a test). The `ctx` of a job, a hook or a cron task has no `client`. `network` is the address with `/32` for IPv4 and its `/64` for IPv6. The server computes it one time for each request, with the rule of the class-R limit: the socket peer, or, behind a trusted proxy (`http.trustedProxy`, `FERROBASE_HTTP_TRUSTED_PROXY`, `--trusted-proxy`), the forwarded client. A route never sees `X-Forwarded-For`, `Forwarded`, `X-Real-IP`, `True-Client-IP` or `CF-Connecting-IP`. A function of `rpc.define` has the same `ctx.client`. See "Behind a reverse proxy" in the main README.
- `ctx.limit` is `kv.limit` of the package (see "KV and cron"). For example, a limit of 5 form posts a minute for each client network:

```ts
routes.post('/submit', async (_request, ctx) => {
    if (ctx.client === null) return new Response(null, { status: 400 })
    const hit = await ctx.limit({ key: `forms:${ctx.client.network}`, max: 5, windowMs: 60_000 })
    return Response.json(hit, { status: hit.allowed ? 200 : 429 })
}, { public: true })
```
- A route cannot set a cookie whose name starts with `__Host-fb_` (the cookies of 1c): the server drops that `Set-Cookie`. The buffer cap for waiting bodies is `--route-calls` times `--route-body-limit-mb`; with large values it is no cap.
- A route call acts for its caller during the whole call: before each write, each `begin` and each commit, the server checks the session again. An ended session, a disabled user, or a role that changed gives `session_ended` (401). A call that outlives its access token (10 min) refuses later writes.

### Pages in a frame of another site

By default, no other site can show a page of the app in a frame (`frame-ancestors 'none'`, `X-Frame-Options: DENY`). `pages.frameAncestors(pattern, fn)` lets the origins that `fn` gives frame the page documents whose path matches `pattern`. It works only while the entry module loads. The example app lets a site frame the form `/p/forms/:token`:

```ts
// server/index.ts: the origins that may frame the form page of a token, else none.
pages.frameAncestors('/p/forms/:token', async ({ params }) => (await kv.get<'any' | string[]>(`embed:${params.token}`)) ?? 'none')

// server/routes.ts: a signed-in user stores the origins of a token. The first user that sets a token owns it.
routes.post('/embeds', async (request, ctx) => {
    // … check the body: { token, origins: 'any' | string[] } …
    const claimed = await kv.set(`embed-owner:${token}`, ctx.user.id, { ifAbsent: true })
    if (!claimed && (await kv.get<string>(`embed-owner:${token}`)) !== ctx.user.id) {
        return Response.json({ error: { code: 'not_owner', message: 'another user owns this token' } }, { status: 403 })
    }
    await kv.set(`embed:${token}`, origins)
    return Response.json({ token })
})
```

```html
<!-- The page of the other site. -->
<script src="https://app.example.com/forms-embed.js"></script>
<script>ferrobaseEmbed(document.getElementById('form'), 'https://app.example.com/p/forms/abc123')</script>
```

- `fn({ params, path }, ctx)` runs at each load of a matched page, with no user. `ctx` is `{ params, admin: { db } }` (frozen). `ctx.admin.db` has full authority; the imported `db` throws `unavailable_here`. The answer is `'any'`, `'none'` or a list of at most 32 origins (`https://host[:port]`, or `http://` for local development). Use `https` origins in production.
- Each failure (a throw, a timeout, a bad answer, one bad origin, the server busy) gives `'none'`, and the page still loads. The server replaces only the `frame-ancestors` part of the policy, and removes `X-Frame-Options` only when an origin can frame the page.
- Each load of a matched page counts in class R, by the client address. At most 4 frame calls run at one time. At most 64 more loads wait, each at most 1 s. A load that finds the queue full, or whose wait ends, gets `'none'`.
- The page runs signed out in the frame: the browser does not send the session cookie to a frame of another site. Give the page a public route for its data, and limit that route with `ctx.limit`.
- The policy holds only for the document that the server sent. A page that allows a frame must not link into the rest of the app and must not offer sign-in.
- Show only the framable screen at each path that the pattern matches: do not put other client screens of the same shape under its prefix. A literal segment matches only its own bytes (`/p/%66orms/x` does not match `/p/forms/:token`).
- A listed origin of the same site as `http.publicUrl`, and an `http` origin on an `https` server, give `'none'`. `isAllowedFrameOrigin(origin)` of `ferrobase:server` checks an origin with the same rule.
- Post a message to the host only at its origin: `location.ancestorOrigins[0]`, else the origin of `document.referrer`, never `'*'` (see `example/app/p/forms/[token].tsx`). In Firefox, a host page that sends no referrer gets no messages.
- In the example, the client picks the token, and the first user that sets it owns it. A real app keeps the owner on its form row, and the server issues the token.
- `ferrobase dev` refuses a frame of another site (403). Test the frame with `ferrobase serve` or `ferrobase test-server`.

The full rules are in the main README (`../README.md`), "A page in a frame of another site". The manifest field `csp.connectSrc` adds origins that the app can connect to (`connect-src`): see "Packages" in the main README.

### Tokens and codes

`tokens.sign` and `tokens.verify` make and check a signed text for a public route. Read these limits before you use them:

- A token works again and again until its end. The server keeps no record of it, so no one can revoke it. Use a short `ttl`, or use a code when one use must end it.
- The `data` of a token is in the text as base64. Its holder can read it. It is not encrypted: put no secret in it.
- A master key rotation (`ferrobase auth rotate-master-key`) or a secrets reset makes each token and each live code invalid: a token answers `invalid_token` and a code answers `invalid_code`. A link that you sent for 30 days stops working. Plan for it, and ask the person for a new link or code.
- `codes.issue` with no `proof` has no cap for one `subject`. An app that issues codes when a person asks must limit that itself, for example with a counter in `kv`. An email-proof code (`proof: 'email'`) has caps of its own, and the server mails it: see "Sessions from a package route" in the main README (`../README.md`).

### Web globals

Server code has this part of the WinterTC minimum common API: `fetch`, `Request`, `Response`, `Headers`, `ReadableStream` (default readers, async iteration, `tee`, `pipeTo` and `pipeThrough`), `WritableStream` and `TransformStream` (a queue counts chunks; a `size()` in a queuing strategy throws a `TypeError`), `CompressionStream` (`deflate-raw`, `deflate`, `gzip`; a call has at most 16 open; each open one counts about 300 KiB in the memory of the call; `new CompressionStream` while the entry module loads throws `unavailable_here`), `Blob` (in memory), `URL`, `URLSearchParams`, `AbortController`, `AbortSignal` (`abort`, `timeout`, `any`), `Event`, `EventTarget`, `DOMException`, `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval`, `queueMicrotask`, `structuredClone`, `atob`, `btoa` and `crypto`. `crypto.subtle` has `digest` (SHA-1, SHA-256, SHA-384, SHA-512), HMAC, AES-GCM and Ed25519. Each other algorithm rejects with a `NotSupportedError`.

These classes are not there: byte streams, `DecompressionStream` (it needs a limit on the size of its output), `FormData`, `File`, `WebSocket`, `EventSource`, `navigator` and `performance`. The TypeScript library of the app is the DOM library, so code that uses them compiles. At run time it throws. Do not use them.

The timers run on the clock of the server. A timer that is still waiting when its call ends is cancelled, with no log event.

### `fetch`

- Only `http` and `https`. The server checks each address of a host name and each IP literal. Loopback, private, link-local (with the metadata address `169.254.169.254`), shared, unspecified, multicast, reserved, unique-local IPv6 and the other special ranges are refused, also in their IPv4-mapped and NAT64 forms. A refused `fetch` rejects with a `TypeError` whose `cause` is `egress_refused`. A host that does not answer gives the cause `network`. The two differ, so server code can learn whether an inside DNS name resolves to a private address: do not pass a URL of a user to `fetch` and show the cause to that user.
- `--fetch-allow-cidr 10.0.0.0/8` opens a range. Give the flag again for each range. A text that is not a CIDR refuses the start, and so does a range of 0 bits (`0.0.0.0/0`, `::/0`). A range also opens the special addresses inside it (loopback, link-local, cloud metadata), and the start warns for that.
- The client follows at most 20 redirects and checks each one. A redirect to another origin drops `Authorization`, `Cookie` and `Proxy-Authorization`. The client reads no proxy from the environment and keeps no cookies.
- One call has at most 8 fetches in flight (`--fetch-calls`), and the process has at most 256 (`--fetch-connections`). The default `User-Agent` is `ferrobase`.
- A fetch has no time limit of its own. It ends with its call, or with its `AbortSignal`. A call that waits for a fetch uses no CPU time. Thus the call ends at the wall backstop `--call-wall-limit-ms` (30 s by default), not at the CPU limit `--call-limit-ms`.

### Settings and secrets of a package

`config.get(key)` and `await secrets.get(key)` read the keys that the package declares. The full key is `pkg.<package>.<key>` (see "Rust packages" in the main README for the sources). A key that the package does not declare throws `config_unknown_key` or `secret_unknown_key`.

- `config.get` is synchronous. It gives a text, an integer or a boolean. A `duration` gives milliseconds. It gives `undefined` when the key has no value and no default. A setting changes at a restart.
- `secrets.get` gives a text, or `null` when the secret has no value. It reads the secret at each call. It works in a route, a job and an `after` run, and inside `db.transaction`. It is refused in a guard, a hook and a data step, and while the module loads (`unavailable_here`).

```ts
import { config, routes, secrets } from 'ferrobase:server'

routes.get('/hello', async () => {
    const greeting = config.get('greeting') ?? 'hello'
    const token = await secrets.get('token')
    return Response.json({ greeting, hasToken: token !== null })
})
```

### KV and cron

- `kv.get`, `kv.set(key, value, { ttl, ifAbsent })`, `kv.delete` and `kv.list({ prefix, after, limit })` keep JSON values (at most 64 KiB) under keys of 1 to 512 bytes. In a hook or in `db.transaction`, a KV call is part of the transaction. A guard cannot use KV.
- `kv.limit({ key, max, windowMs })` counts one hit on a fixed-window counter of the package, and gives `{ allowed, remaining, retryAfterMs }`. The first counted hit starts a window of `windowMs`. A hit counts only while the window has fewer than `max` hits. A refused hit does not count. A counted hit gives `remaining` = `max` minus the count and `retryAfterMs: 0`; a refused hit gives `remaining: 0` and the milliseconds to the end of the window (at least 1). `key` is 1 to 512 bytes of UTF-8, `max` a whole number from 1 to 1,000,000, `windowMs` a whole number from 1 ms to 30 days; a value out of its range is a `TypeError`. Parallel hits never count more than `max`. In a hook or in `db.transaction` a hit is part of the transaction, and a rollback takes it back: call an abuse limit outside `db.transaction`. The counters are not KV rows (`kv.list` does not show them). The trim deletes a counter whose window ended, and an uninstall of the package deletes its counters.
- `cron.schedule(name, spec, job, { payload })` runs a job on a schedule while the entry module loads. `spec` has five fields (minute, hour, day of the month, month, day of the week) and is in UTC. A run that a stop of the server missed runs one time. A run is a job, so it can run twice: write the job to be safe to run again.

### `after` hooks: safe to run again

The commit of a write stores one run for each `after` hook of each changed record. A run that throws, passes its limit or is cut by a stop runs again later, with the delays and the attempts of a job. Thus a run happens at least one time, and it can happen more than one time. The main README has the full rules ("`after` hooks are durable").

- Make each `after` hook safe to run again. Its writes through `db` have write keys, so a write that committed is not done again.
- For an effect outside the database (a mail, a `fetch`), use `run.id` as the key. The context has `run: { id: string; attempt: number }` (type `AfterRun`). `id` is the same at each attempt, and `attempt` is 1 for the first attempt.
- `record` is the row at the commit. The runs have no order. When the hook needs the current row, read it with `db.get`.
- A waiting run runs with the values that the current build captures, so a handler reads what it needs from the record and the context, not from captured values.
- Register a given function once for each collection and operation. A loop that registers one arrow for several operations is fine. A second registration of the same function on the same collection and operation stops the load (`after_hook_duplicate`). The load finds a duplicate by its fingerprint. Thus two inline functions with the same source text in one module are also refused. The same text in two modules is not a duplicate. The fingerprint of an inline function holds the path of its module, so a move of the file ends the waiting runs of its hooks as gone (`after_hook_gone`).
- An argument of `hooks.after` must be an inline function, a name of a function of the module, or an import. The import can be of the app, of a package (its bare entry or a subpath), or of npm. Else the build stops (`after_hook_function`).
- Call `hooks.after(...)` on the `hooks` import of `ferrobase:server`. A call of another form (for example `const { after } = hooks`) has no fingerprint, and the load stops (`after_hook_fingerprint`).
- The fingerprint of an npm import is the import source, the export name and the version. An update of the npm package ends the waiting runs of its hooks as gone (`after_hook_gone`).

### The DAV package: `dav.files`, `dav.calendars`, `dav.addressbooks` and `dav.hooks`

The Rust package `dav` serves rows of the app to WebDAV clients (see "DAV" in the main README). A package that gives it entries names `dav` in `peerVersions`. Then `ferrobase types` adds the types of the four registries of `dav` to the declaration file of the package, so `registries.provide` checks each value.

One call of `registries.provide('dav.files', …)` gives one entry (`DavFilesEntry`):

```ts
import { registries } from 'ferrobase:server'

registries.provide('dav.files', {
    name: 'drive', // ^[a-z][a-z0-9-]{0,31}$, not `inbox` or `outbox`
    aliases: ['/drive'], // optional, at most 4
    items: {
        collection: 'drive/items', // a collection of this package
        parent: 'parent', // a relation to the same collection, the first field of an index; empty for a root row
        name: 'name', // text
        folder: 'is_folder', // bool
        file: 'file', // a file field
        owner: 'owner', // a relation to users
        members: { collection: 'drive/shares', item: 'item', user: 'user' }, // optional: shares
        deletedAt: 'trashed_at', // optional date: a DELETE sets it in place of a delete
        modified: 'updated', // optional date: getlastmodified
    },
})
```

One call of `registries.provide('dav.calendars', …)` gives one entry (`DavCalendarEntry`), an object. An app with two entries calls `provide` two times:

```ts
registries.provide('dav.calendars', {
    name: 'calendar', // ^[a-z][a-z0-9-]{0,31}$, not `inbox` or `outbox`
    aliases: ['/calendar'], // optional, at most 4
    schedulingDefault: true, // optional
    parent: {
        collection: 'calendar/calendars', // the calendars: a collection of this package
        owner: 'owner', // a relation to users
        members: { collection: 'calendar/members', parent: 'calendar', user: 'user', color: 'color' }, // optional
        name: 'name', description: 'description', color: 'color', timezone: 'timezone', order: 'sort', // optional
        deletedAt: 'deleted_at', // optional date: a soft delete hides the calendar
    },
    objects: {
        collection: 'calendar/events', // the events and the tasks
        parent: 'calendar', // the relation to the calendar, the first field of an index
        raw: 'ics', // text: the .ics bytes of the client
        mark: 'ics_mark', // text: the index mark
        href: 'dav_name', // text: the name that the client chose; unique index (parent, href)
        deletedAt: 'deleted_at', // optional date
        modified: 'updated', // optional date: the DTSTAMP of a text that dav builds from the index
        index: {
            uid: 'ical_uid', // text; index (parent, uid)
            component: 'kind', // text, or an enum with VEVENT and VTODO
            start: 'start', end: 'ends', recurrenceEnd: 'recurrence_end', // dates (ms UTC)
            allDay: 'all_day', // bool
            summary: 'title', description: 'description', location: 'location', tz: 'timezone', // optional text
            rrule: 'recurrence', status: 'status', transp: 'busy_status', organizer: 'organizer_email', // optional text
            due: 'due', // optional date
        },
    },
    components: ['VEVENT', 'VTODO'],
})
```

- `dav` fills the `index` columns, `raw`, `mark` and `href` at each DAV write. The web app reads the index columns and can write them: a GET then merges the changed columns into the stored text (the mark tells `dav` that they changed). A row that the web app makes with an empty `raw` gets a text that `dav` builds from the index.
- A column cannot be named `end`, because the schema refuses SQL keywords. The example package `calendar` uses `ends`.
- Give `objects.modified` a column that a `before` hook sets at each write (the example does this), so that a built text has a `DTSTAMP` that changes with the row.

One call of `registries.provide('dav.addressbooks', …)` gives one entry (`DavAddressbookEntry`). `parent` and `objects` have the form of a calendar entry:

```ts
registries.provide('dav.addressbooks', {
    name: 'contacts', // ^[a-z][a-z0-9-]{0,31}$, not `inbox` or `outbox`
    aliases: ['/contacts'], // optional, at most 4
    versions: ['4.0', '3.0'], // optional: the served vCard versions; the first is the version of a built card
    parent: {
        collection: 'contacts/books',
        owner: 'owner',
        members: { collection: 'contacts/members', parent: 'book', user: 'user' }, // optional
        name: 'name', description: 'description', deletedAt: 'deleted_at', // optional
    },
    objects: {
        collection: 'contacts/cards',
        parent: 'book',
        raw: 'vcf',
        mark: 'vcf_mark',
        href: 'dav_name',
        deletedAt: 'deleted_at', // optional date
        modified: 'updated', // optional date
        index: {
            uid: 'uid', // required
            fullName: 'full_name', givenName: 'given_name', familyName: 'family_name', // optional text
            email: 'email', phone: 'phone', org: 'org', title: 'title', note: 'note', // optional text
            kind: 'kind', // optional: text, or an enum with individual and group
        },
    },
})
```

`dav.hooks` takes one function for each package, `RegistryFunction<DavHookInput, DavHookResult>`. `dav` calls it before a write (`beforeWrite`), before a DELETE (`beforeDelete`) and before it answers a calendar or card text that it builds from the index (`read`), for an entry of the package, as the signed-in user, with a limit of 5 s:

```ts
interface DavHookInput {
    event: 'beforeWrite' | 'beforeDelete' | 'read' | 'delivered'
    kind: 'calendars' | 'addressbooks' | 'files' // the registry of the entry, with no `dav.`
    entry: string
    user: string
    resource?: string | null // the parent id for a new row, else the row id
    create?: boolean
    index?: Record<string, unknown>
    set?: Record<string, unknown> // the columns that dav writes
    row?: Record<string, unknown>
    method?: string
    uid?: string
    organizer?: string
}

type DavHookResult =
    | { ok: true; set?: Record<string, unknown>; index?: Record<string, unknown> }
    | { refuse: { status: 403 | 409 | 507; reason: string } }
```

- `{ ok: true, set }` adds columns to the write. Only `beforeWrite` takes `set`. A `set` key must be a column of the collection that the write changes, and the entry must not map it. A write of an event, a task or a file row changes the object collection. A write of a calendar or an address book (MKCALENDAR, MKCOL, or a PROPPATCH of a mapped property) changes the parent collection: then `index` is empty and `set` holds parent columns. A hook that adds an event column to each `beforeWrite` thus fails at MKCALENDAR; look at `index` or at the columns in `set` first.
- `read` gets `row` (the row as the user reads it) and `index` (its index values). `{ ok: true, index }` changes the values that the text is built from. Only `read` takes `index`. Each key must be an index key of the entry kind (`summary`, `start`, …), with a value of its type. The ETag is the hash of the built text, so a hook that gives other values at each call changes the ETag at each read.
- `{ refuse }` answers the client with that status, the code `dav_hook_refused` and the reason.
- A throw, a time-out or a wrong result answers 500 with an error id in the body, and the log line `dav_hook_failed` has the same id. Nothing is written, and a failed `read` gives no text.
- The event `delivered` does not come in this version (it is for scheduling).

### Tests

`@ferrobase/client/testing` starts `ferrobase test-server` for the tests of an app. To use a binary that is not `ferrobase` on the PATH, give its path as the option `binary` of `startServer`. If you do not give `binary`, `startServer` uses `FERROBASE_BIN`. A test that gives `binary` does not change the environment of its own process.

```ts
import { startServer } from '@ferrobase/client/testing'

const server = await startServer({ app: '/path/to/app', prebuilt: '/path/to/web-build', binary: '/path/to/ferrobase' })
await server.clock.advance(60_000) // moves the clock of jobs, cron, timers and auth
await server.jobs.idle() // nothing is due NOW and no job runs; rejects with `job_end_failed` when the end of a run was not stored
await server.jobs.drain({ withinMs: 120_000 }) // also runs each delayed job and retry that is due within 120 s
const { jobs, more } = await server.jobs.list() // the queued jobs, at most 1,000
const { afterFailed, afterAttemptsFailed } = await server.hooks.settled() // no `after` run is running or due
const answer = await server.fetch('/api/notes/hello')
await server.stop()
```

`server.jobs.drain` takes `withinMs` (default 0, at most 2,592,000,000, which is 30 days) and rejects with `drain_limit` after 1,000 moves of the clock.

The `key` of a job of `server.jobs.list()` is the key as the server stores it. For a job that another package enqueued, it is `<caller>\0<key>`: the name of the package that called, a NUL character, then the key.

`server.hooks.settled()` resolves when no `after` run is running or due now. A run that waits for a later retry does not hold it: to reach a retry, move the clock with `server.clock.advance`. It gives `{ afterFailed, afterAttemptsFailed }` (type `HooksSettled`): the `after` runs that ended `failed`, and the failed attempts, since the start or the last reset. A run whose end the server could not store (a storage error) counts as failed too. A test can check that both are 0. When the after runner has stopped, the server answers 503 (`server_stopping`), and `settled()` throws.

The schedules of `cron.schedule` run by the time of the server clock. A move of the clock reaches them, and so does the time that passes. To keep a schedule out of a test, hold the schedules:

- `startServer({ app, cron: 'held' })` holds them (`--set test.cron=held`; the default is `real`). A schedule then fires only when `server.clock.advance` or `server.jobs.drain` moves the clock to its time or past it. The time that passes fires nothing. A reset keeps the hold.
- `server.cron.run(packageName, name)` fires one schedule now, and keeps its next run. It works with and without the hold. It resolves when the job is queued, so `server.jobs.idle()` waits for the run. A schedule that the package does not have rejects with `unknown_schedule`. A waiting job can already have the key of the run. Such a job is from a run of the same millisecond, or from app code that used this key. The run then adds no job and rejects with `already_queued`.

`serve` and `dev` refuse the key `test.cron`. Another value than `held` or `real` stops the start with `invalid_config`.

The options of `startServer` are `app` (required), `prebuilt`, `env`, `settings`, `throttles`, `cron` and `binary`. `prebuilt` is a directory that `ferrobase build` made (`--prebuilt`): the server then builds nothing. Without `prebuilt`, the server builds the web app one time into a private temporary directory, and each reset uses that build. `env`, `settings` and `throttles` are below.

The server is a child process of the test (`server.pid` is its process id). It stops when its stdin closes, so it stops also when the test process dies by SIGKILL.

`server.signIn({ role })` makes a user with that role (default `member`; the role must be one of `auth.roles` of the app) and gives `{ id, token, fetch }`. `fetch` is `server.fetch` with `Authorization: Bearer <token>`, so a test calls a private route as a signed-in user:

```ts
const alice = await server.signIn({ role: 'member' })
const answer = await alice.fetch('/api/notes/notes/n1/title')
```

`startServer({ trustProxy: true })` starts the server with `--trusted-proxy 127.0.0.1/32`: the loopback address of the test is then a trusted proxy. `server.fetchFrom(address, path, init)` and `user.fetchFrom(...)` send the request with `X-Forwarded-For: <address>`, so `ctx.client.address` of the route is `address`. `address` must be an IPv4 or IPv6 address, else `fetchFrom` throws a `TypeError`. An IPv6 zone (`fe80::1%eth0`) has no meaning to the server: it drops the zone. Without `trustProxy`, `fetchFrom` throws an `Error` and sends nothing, because the server would ignore the header. A test of the route `/submit` above:

```ts
const server = await startServer({ app, prebuilt, binary, trustProxy: true })
const statuses: number[] = []
for (let submit = 0; submit < 6; submit++) {
    statuses.push((await server.fetchFrom('203.0.113.1', '/api/notes/submit', { method: 'POST' })).status)
}
expect(statuses).toEqual([200, 200, 200, 200, 200, 429])
expect((await server.fetchFrom('203.0.113.2', '/api/notes/submit', { method: 'POST' })).status).toBe(200)
```

`server.listeners` has the address of each JS listener that the app defines, by its full name. `test-server` binds each one on `127.0.0.1` with a free port, in plain mode (no TLS). An app with no JS listener gets an empty map. A test connects with `node:net`:

```ts
import net from 'node:net'

const alice = await server.signIn({ role: 'member' })
const socket = net.connect(server.listeners['notes.hello']) // { host: '127.0.0.1', port }
// The listener greets, then reads `AUTH <token>` and `QUIT`.
socket.write(`AUTH ${alice.token}\r\n`)
```

The idle limit and the frame limit of a listener connection run on the clock of the server, so `server.clock.advance(ms)` moves them. The call limit runs on the real timer. The listener of the example app is `example/packages/notes/server/hello-listener.ts`, and its test is `hello-listener.test.ts`.

### Seeds

`packages/<name>/seed.ts` makes the users and the rows of a test. It imports `defineSeed` from `@ferrobase/client/seed`, which gives the types of `ctx` (`env`, `clock`, `id`, `newId`, `put`, `db`, `users`, `files`, `assets`, `log`):

```ts
import { defineSeed } from '@ferrobase/client/seed'

export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', role: 'member', password: 'seed-password' })
    await ctx.put('notes/notes', { id: ctx.id('first'), title: 'First note', private: false, owner: ann.id })
})
```

`startServer({ app, env })` passes `env` as `--env` (without it: the setting `seed.env`, else `test`). An app that has a seed starts with the seeded rows of that environment, which the server restores from a snapshot after the first start. The ids are the same at each run and on each machine, so a test can write them as literals.

Three options set the server code of the test server. If you do not give them, the defaults are those of `serve`:

- `sharedIdleRuntimes`: the idle runtimes that each shared thread keeps (`FERROBASE_SERVER_CODE_SHARED_IDLE_RUNTIMES` of the child). A whole number of 0 or more.
- `afterHookConcurrency`: the `after` runs at one time (`FERROBASE_SERVER_CODE_AFTER_HOOK_CONCURRENCY` of the child). A whole number of 1 or more.
- `alwaysReuseRuntimes: true`: starts the server with `--always-reuse-runtimes`, so each shared thread gives the runtime of each clean call to the next call. A fault that depends on module state then shows at once.

`startServer` throws before it starts the child when a number is not valid. A `FERROBASE_SERVER_CODE_*` variable of the test process also applies to the child, and an option of `startServer` wins over it. A `serverCode.*` key of the `settings` option wins over both, as `--set` does.

A seed writes its dates relative to the anchor day of the run with `ctx.clock` (`day`, `utcOffsetMinutes`, `at(interval, day?)`, `dayAt(spec)`). `@ferrobase/client/seed` also exports `at(interval, anchor)` and `dayAt(spec, anchor)` and the types `SeedAnchor`, `SeedInterval` and `DaySpec`. They have no Node import, so a test in Node, a browser test and a seed can all import them. `server.seed` is `{ day, startMs, utcOffsetMinutes, env, key }` from the ready line (`undefined` when the app has no seed), and it fits `SeedAnchor`, so a test computes the value that the seed wrote:

```ts
import { at, dayAt } from '@ferrobase/client/seed'

if (server.seed === undefined) throw new Error('the app has no seed')
expect(task.due).toBe(at('+1d10m', server.seed))
expect(task.start).toBe(dayAt({ months: -3, day: 1 }, server.seed))
```

In Node, a bad interval or spec throws `RangeError`, and a wrong type throws `TypeError`. In a seed, `ctx.clock` throws `invalid_seed_date`. See "Seed dates" in the main README for the interval grammar and the forms of `spec`.

`server.signInAs(email)` gives `{ id, token, fetch }` for a user that exists, with no password. It is for tests that run in Node. A native e2e test signs in with the password of the seed through the sign-in screen of the app. See "Seed data" in the main README.

`server.session(email, { cookie: true })` gives the same, and `setCookie`: the `Set-Cookie` of the refresh token, as a browser sign-in gives it (`__Host-fb_refresh=…; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=…`). The refresh token is only in that value. A browser test puts the cookie in the jar of its browser context. At its start, the web client refreshes the session with the cookie, but only when its localStorage names a last user and has no sign-out mark. `webSessionKeys(url)` gives these two keys for the server URL of the web client: `user` (put the user id there) and `signedOut`. `@ferrobase/playwright` does both steps in `signInPage`.

`server.sessionClaim(email)` is for a browser that must not get the control token. It makes the same session, but its answer has `claim` in place of the cookie: a code of 32 random bytes. `POST /_test/claim` with the JSON body `{"code": claim}` and no control token answers the `Set-Cookie` of that session one time. A code that is used, unknown, or older than 30 s on the server clock gets 403 `forbidden`, and `server.reset()` ends each code. The route keeps the other checks of the control routes: a loopback peer, the server's own host, and JSON. A Playwright test posts the code through `context.request`, so the cookie lands in the jar of the context.

The server captures its mail and its push, and sends none:

- `server.mail({ to?, kind?, settle? })` gives the captured mails, the oldest first: `{ to, kind, subject, text, html, link, replyTo }`. `kind` is `app` for a mail of server code, and `invite`, `reset`, `verify`, `email_change` (and the other kinds of auth) for a mail of auth. The server keeps the last 1,000 mails. `server.reset()` empties them. A mail of auth goes through a queue after the request that caused it. With `settle: true` (the default), the server first waits until that queue is empty and no mail of it is in progress, then reads the mails. The wait ends when the queue drains: it does not wait for a mail that no request queued. With `settle: false` it reads at once. A mail of server code is there when `mail.send` has answered. Its `to` is the first `to` address, and it also has the fields that it uses of `replyToName`, `fromName`, `recipients` (`{ to, cc?, bcc? }`, each a list of `{ address, name? }`; a `bcc` address is only here), `headers` and `attachments` (`{ name, type, bytes, sha256 }`, never the content).
- `server.droppedMail({ to?, kind?, settle? })` gives the mails that auth did not send and that no error reports, the oldest first, with the same filters and settle: `{ to, kind, reason }`. `to` is the address in lower case (`null` when the request named no valid address, or the user has no address). `reason` is one of `DROP_REASONS`:
  - `throttled`: a limit of class M stopped it. Only when the throttles count (see below).
  - `unknown_target`: no user can take the mail. This is a password reset or a sign-in code for an address of no user, a request that named no valid address, or a mail to a user with no address: an email verification, an invite sent again, or a manager's reset link with `sendMail` and no `sendTo`. The route sends no mail, and its answer does not show it.
  - `queue_full`: the mail queue of auth was full.
  - `lookup_bound`: a sign-in code request got no task, because too many lookups ran at one time.
  - `render_failed`: the mail templates did not render the mail.
  - `failed`: the lookup of a password reset or a sign-in code request failed after the answer (a storage error or a failure of the random source).

  Out of scope: a notice that no request asked for (the impersonation notice, the password-changed notice), and a mail dropped at shutdown.

  A test reads this list, so it does not wait for a mail that will not come. The server keeps the last 1,000. `server.reset()` empties them.
- `server.push()` gives the last 100 captured pushes: `{ at, device, user, platform, environment, bundle, payload }`, with no device token.

`server.stats()` gives `{ openSockets, droppedMails }`: the number of open sync sockets, and the number of mails that auth dropped since the start or the last reset (also those past the last 1,000 of `droppedMail()`).

The auth throttles (the limits of spec 14.2: sign-in failures, mail requests, requests of each client address) are held by default. One test worker is one client address, and a long suite on one worker passes the limits of one address: 30 mail requests in 15 minutes, 3 mails to one address in an hour, 600 requests in 5 minutes. With the throttles held, each request passes and nothing counts. The limits of the connections of package listeners, and the database counters of the wrong codes of a second factor, still apply. A test of a limit turns the throttles on:

- `startServer({ app, throttles: true })` counts them from the start (`--set test.throttles=on`).
- `server.reset({ throttles: true })` counts them in the new database only. The next `server.reset()` goes back to the value of the start.

`serve` and `dev` always count their throttles, and refuse the key `test.throttles`.

`server.records` reads and writes records with full authority, as server code does. Validation, the constraints and the hooks of the server code apply. The rules do not apply. `get(collection, id)` gives the record or `null`. `create(collection, data)` gives the stored record, with a new id when `data` has none. `update(collection, id, data)` changes the fields of `data`. `delete(collection, id)` deletes the record. A refusal rejects with the code of the server (`invalid_row`, `rejected`, `not_found`, …). The auth tables are protected: an update of `users` that sets `superuser`, `disabled`, `email` or `username` is refused with 403 `forbidden`, a create in `users` is refused with 403 `forbidden`, and a private table (a name that starts with `_`, such as `_credentials`) cannot be named (400 `bad_request`). Make users with `server.signIn()` or a seed.

The server has a data directory of its own that it removes at its end. The control routes below `/_test/` answer only a peer on a loopback address that sends JSON to the server's own host with the control token: `test-server` makes a random token at each start (the same across resets) and prints it only in its ready line, as `controlToken`. Each control call sends it in the header `x-ferrobase-control` (`CONTROL_HEADER`); a call with no token or another token gets 403 `forbidden`. The harness reads the token from the ready line and sends it. The token is a secret of the run: never send it from a browser, so that it is never in a trace or a report. The one route with no token is `/_test/claim` (see `sessionClaim` above). `serve` and `dev` have no control route: each `/_test/` path gets the answer of a path that does not exist. The clock moves the jobs, the cron, the timers and auth. `Date` of server code reads it too, in each call: a route, a job, a hook and a guard. It does not move the limits of hooks and calls: a test cannot make a call time out with the clock.

`server.seed` is `{ day, startMs, utcOffsetMinutes, env, key }` for an app that has a seed: the UTC day and the start of the seed clock, the setting `seed.utcOffsetMinutes`, the seed environment, and the key of the snapshot. `server.setupToken` is the setup token while no user is a superuser: `POST /api/auth/setup` with it makes the first superuser. It is the bare token, also when `auth.urls.setup` is set.

`server.reset()` puts the server back at its start under the same URL: the seed snapshot (or an empty database), and a new setup token. Open sync sockets close with 1012. `server.reset({ throttles: true })` also counts the auth throttles in the new database (see above). It gives `{ seed, setupToken }` of the new database, and `server.seed` and `server.setupToken` give them from then on:

```ts
afterEach(async () => {
    await server.reset()
})
```

`settings` gives settings to the server, each one as `--set <key>=<value>`. The server sets `mail.*`, `push.*`, `tls.*`, `http.publicUrl` and `listeners.*` itself, and refuses them. A link template must have the origin of the server, and its port is not known before the start. Write `{origin}` at the start of the template, and the server puts in `http://127.0.0.1:<port>`. This works in `auth.urls.reset`, `verify`, `emailChange`, `invite`, `setup` and `oauthReturn`:

```ts
const server = await startServer({ app, settings: { 'auth.urls.invite': '{origin}/invite#token={token}' } })
// The invite mail has the link http://127.0.0.1:<port>/invite#token=fb_invite_…
```

The clocks:

- At the start and at each reset, the clock of the server is at `server.seed.startMs`. With no seed, it is at the real time. With `settings: { 'seed.clock': 'now' }`, it is also at the real time. The seed starts at the time of the start of the server. Each reset restores that snapshot and sets the clock to the real time of the reset.
- A reset ends each session of before it: the access token and the refresh token are refused (401). This is also true for a user that the seed snapshot brings back. Sign in again after a reset.
- A move of the clock past `auth.accessTokenSeconds` (600 by default) ends each access token: the server refuses it (401). The refresh token of the session still works, and gives a new access token. The auth writes of a seed use the clock that auth reads in that process: the users, keys and tokens of a snapshot have seed-clock times, near `startMs`, and an in-place seed run (`ferrobase seed` against a running test server) writes on the server clock, with each advance.
- A snapshot with `seed.clock` `fixed` keeps its day for ever. With `today`, the day is in the key, so a new day makes a new snapshot. With `now`, the time is in the key, so each start of the server makes a new snapshot.
- Auth reads the clock of the server too. `server.clock.advance(ms)` moves the end of sessions (`auth.sessionMaxDays`, `auth.sessionIdleDays`), of access tokens (`auth.accessTokenSeconds`), and of invite, reset and other links. A reset sets the clock for auth as for the rest of the server.
- TOTP: the server checks a code against its own clock. Make the code at `await server.clock.now()`, not at the `Date.now()` of Node, or a code made after an advance is refused.
- OIDC: the server checks the `iat` and `exp` of an ID token against its own clock. A mock provider signs its tokens with the server time (`await server.clock.now()`), or a token made after an advance is refused as not yet valid or expired.
- `server.clock.now()` gives the time of the server. This harness does not change the clock of the browser (`@ferrobase/playwright` sets it by default). A test that needs the browser to show the dates of the server sets it: `page.clock.setSystemTime(await server.clock.now())`.
- The client judges the `expiresAt` of each access token on the server clock. At each token (a sign-in, a refresh, a `token` frame, an impersonation), it keeps the offset: the `iat` of the token (a second of the server clock) minus the local time. It then compares `expiresAt` with the local time plus that offset. So a browser clock that is far from the server clock (a seed clock in the past, a wrong device clock) does not make each token look ended, and the client makes no renewal for each call. The offset is short by the delay of the answer, at most some seconds. After an advance of the server clock only, the offset is old: the client can think that its token is still valid, and the server refuses it (401 `token_expired`). The client then refreshes, which takes a new offset, or signs out when the session has ended.
- Files stay on the clock of the server. A test that mixes the "today" of the server and of the browser must set the browser clock.
