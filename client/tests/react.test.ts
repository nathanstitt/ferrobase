// The provider and hooks of `@ferrobase/client/react` (4e Task 9). Components render with `renderToString`, which is
// synchronous; the connection is a fake socket's, so that no server runs.

import { createElement, type ReactElement } from 'react'
import { renderToString } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { type Connection, connect, FerrobaseError } from '../src/index.ts'
import { createFerrobaseContext, FerrobaseProvider, useFerrobase, useFerrobaseCollection, usePackage } from '../src/react.ts'
import { and, collection, defineSchema, ferrobaseSchema, text } from '../src/schema.ts'
import { fakeSockets, fakeToken } from './fake-socket.ts'
import schema from './fixtures/expand/schema.ts'

const connections: Connection[] = []

function makeConnection(): Connection {
    const connection = connect({ url: 'ws://fake/ws', auth: () => fakeToken('alice'), webSocketFactory: fakeSockets().factory })
    connections.push(connection)
    return connection
}

afterEach(() => {
    for (const connection of connections.splice(0)) {
        connection.close()
    }
})

function UserId(): ReactElement {
    return createElement('span', null, useFerrobase().userId)
}

describe('the provider and hooks of packages', () => {
    it('a_component_below_the_provider_reads_the_value', () => {
        const value = createFerrobaseContext(makeConnection(), 'user-1')
        const html = renderToString(createElement(FerrobaseProvider, { value }, createElement(UserId)))
        expect(html).toBe('<span>user-1</span>')
    })

    it('outside_a_provider_the_hook_throws', () => {
        let thrown: unknown
        try {
            renderToString(createElement(UserId))
        } catch (error) {
            thrown = error
        }
        expect(thrown).toBeInstanceOf(FerrobaseError)
        expect(thrown).toMatchObject({ code: 'ferrobase_provider_missing' })
    })

    it('one_collection_for_each_package_and_name', () => {
        const connection = makeConnection()
        const value = createFerrobaseContext(connection, 'user-1')
        const notes = value.collection({ package: 'expand', collection: schema.notes })
        expect(value.collection({ package: 'expand', collection: schema.notes })).toBe(notes)
        expect(value.collection({ package: 'other', collection: schema.notes })).not.toBe(notes)
        expect(value.collection({ package: 'expand', collection: schema.authors })).not.toBe(notes)

        // A second value has a cache of its own.
        const second = createFerrobaseContext(makeConnection(), 'user-2')
        expect(second.collection({ package: 'expand', collection: schema.notes })).not.toBe(notes)

        // A built-in collection has no package (ruling 57): one object, and not a package collection.
        const users = value.collection({ collection: ferrobaseSchema.users })
        expect(value.collection({ collection: ferrobaseSchema.users })).toBe(users)
        expect(users).not.toBe(notes)
        expect(value.collection({ package: 'expand', collection: schema.authors })).not.toBe(users)
    })

    it('a_second_handle_with_the_same_name_gets_its_own_collection', () => {
        const value = createFerrobaseContext(makeConnection(), 'user-1')
        const notes = value.collection({ package: 'expand', collection: schema.notes })
        // A handle of another schema file (or of a schema module that dev evaluated again) with the same name.
        const copy = { ...schema.notes }
        const other = value.collection({ package: 'expand', collection: copy })
        expect(other).not.toBe(notes)
        expect(value.collection({ package: 'expand', collection: copy })).toBe(other)
        expect(value.collection({ package: 'expand', collection: schema.notes })).toBe(notes)
    })

    it('ferrobase_is_no_package_name', () => {
        const value = createFerrobaseContext(makeConnection(), 'user-1')
        expect(() => value.collection({ package: 'ferrobase', collection: ferrobaseSchema.users })).toThrow(FerrobaseError)
        expect(() => value.collection({ package: 'ferrobase', collection: ferrobaseSchema.users })).toThrow(/ferrobase/)
    })

    it('core_is_a_package_name', () => {
        // The built-in schema is named `ferrobase`, so a package can be named `core`.
        const value = createFerrobaseContext(makeConnection(), 'user-1')
        const packageSchema = defineSchema({ things: collection({ fields: { title: text() }, rules: { read: () => and() } }) })
        const things = value.collection({ package: 'core', collection: packageSchema.things })
        const info: unknown = things.utils.ferrobase
        expect(info).toMatchObject({ address: 'core/things' })
    })

    it('a_new_connection_needs_a_new_value', () => {
        // The value holds one connection: a shell that makes a new connection (a reconnect with a new object, a reload
        // after 4005) makes a new value for it, and the provider then gives the new value.
        const first = makeConnection()
        const value = createFerrobaseContext(first, 'user-1')
        expect(value.connection).toBe(first)
        const second = makeConnection()
        const next = createFerrobaseContext(second, 'user-1')
        expect(next.connection).toBe(second)
        expect(next.collection({ package: 'expand', collection: schema.notes })).not.toBe(
            value.collection({ package: 'expand', collection: schema.notes })
        )
        function Reader(): ReactElement {
            return createElement('span', null, useFerrobase().connection === second ? 'second' : 'first')
        }
        expect(renderToString(createElement(FerrobaseProvider, { value: next }, createElement(Reader)))).toBe('<span>second</span>')
    })

    it('usePackage_binds_the_package_once', () => {
        const value = createFerrobaseContext(makeConnection(), 'user-1')
        const seen: unknown[] = []
        function Reader(): ReactElement {
            const notes = usePackage('expand')
            seen.push(notes.name, notes.collection(schema.notes))
            return createElement('span')
        }
        renderToString(createElement(FerrobaseProvider, { value }, createElement(Reader)))
        expect(seen).toEqual(['expand', value.collection({ package: 'expand', collection: schema.notes })])
    })

    it('the_hook_gives_the_cached_collection', () => {
        const value = createFerrobaseContext(makeConnection(), 'user-1')
        const seen: unknown[] = []
        function Reader(): ReactElement {
            seen.push(useFerrobaseCollection({ package: 'expand', collection: schema.notes }))
            return createElement('span')
        }
        renderToString(createElement(FerrobaseProvider, { value }, createElement(Reader)))
        expect(seen).toHaveLength(1)
        expect(seen[0]).toBe(value.collection({ package: 'expand', collection: schema.notes }))
    })
})
