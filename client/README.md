# @ferrobase/client

The TypeScript client of Ferrobase. The main README (`../README.md`) has the full guide. This file lists the parts of the package.

## Exports

| Import | What it holds |
|---|---|
| `@ferrobase/client` | `connect`, `ferrobaseCollection`, `createFerrobaseCollection`, `ferrobaseAggregate`, `newId`, `FerrobaseError`: the connection and the collections of TanStack DB |
| `@ferrobase/client/schema` | `defineSchema`, `collection`, the field types and the rule builders: the `schema.ts` of a package |
| `@ferrobase/client/filter` | The builder functions of a filter (`and`, `or`, `not`, `eq`, `ne`, `gt`, `gte`, `lt`, `lte`, `isNull`, `inList`) and the field references. Server code uses them for `where` of `db.find` |
| `@ferrobase/client/server` | The types of the module `ferrobase:server` (`hooks`, `jobs`, `db`, `can`, `authorize`, `reject`, `log`, `newId`) for server code. `ferrobase types --app <dir>` writes the declaration file that adds the schemas of the app. Server code does not import this path: it imports `ferrobase:server` |

## Errors

A failed write, and a failed subscription, give a `FerrobaseError`:

- `code`: the error code. The codes that server code can cause are `rejected` (a hook refused the write with `reject`), `server_error` (a hook threw, ran out of memory, or the server could not do the write; the message has no detail), `hook_timeout` and `server_busy`.
- `reason`: the code of the app. For `rejected` it is the first argument of `reject(code, message, { field })`.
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

The client sends a write again, with its key, after `server_busy` and after `hook_timeout`: up to 5 times in a row, with a wait that doubles from 1 s. After that the app gets the error. It does not send a write again after `server_error` or `rejected`: the same write would give the same answer.
