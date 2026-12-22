// The expand paths that the types of a collection handle allow. `expectTypeOf` does nothing at run time: `tsc`
// and the vitest type check read this file. A line with `@ts-expect-error` must be a compile error, so that a
// type that stops refusing it fails the check.

import { describe, expectTypeOf, it } from 'vitest'
import type { CollectionHandle, ExpandPath } from '../src/index.ts'
import { collection, defineSchema, eq, ferrobaseSchema, type FieldMap, int, relation, text, user } from '../src/schema.ts'
import big from './fixtures/schema-50.ts'
import links from './fixtures/schema-50-links.ts'

const definitions = {
    notes: collection({
        fields: {
            title: text({ required: true }),
            owner: relation('users', { required: true }),
            author: relation('authors'),
            // A self relation.
            parent: relation('notes'),
            // A link with a read rule: no path goes through it.
            reviewer: relation('authors'),
        },
        fieldRules: { reviewer: { read: (note) => eq(note.owner, user.id) } },
    }),
    authors: collection({
        fields: { name: text({ required: true }), salary: int() },
        // A read rule on a field that is not a link: it changes no path.
        fieldRules: { salary: { read: (author) => eq(author.id, user.id) } },
    }),
    comments: collection({
        fields: {
            note: relation('notes', { onDelete: 'cascade' }),
            // Two links to the same target.
            author: relation('authors'),
            editor: relation('authors'),
            body: text(),
        },
    }),
}
const schema = defineSchema(definitions)

type Notes = typeof schema.notes
type Authors = typeof schema.authors
type Comments = typeof schema.comments

/** Accepts only the expand paths of `handle`. Only the type check reads the calls. */
function paths<C extends CollectionHandle>(_handle: C, ..._paths: ExpandPath<C>[]): void {}

/** Code that only the type check reads: it is not run. */
function typeOnly(_code: () => void): void {}

type NameOf<C> = C extends CollectionHandle<FieldMap, PropertyKey, infer N, unknown> ? N : never
type SchemaOf<C> = C extends CollectionHandle<FieldMap, PropertyKey, string, infer S> ? S : never

describe('CollectionHandle', () => {
    it('carries its name and the definitions of its schema as phantom types', () => {
        expectTypeOf<NameOf<Notes>>().toEqualTypeOf<'notes'>()
        expectTypeOf<NameOf<Comments>>().toEqualTypeOf<'comments'>()
        expectTypeOf<SchemaOf<Notes>>().toEqualTypeOf<typeof definitions>()
        expectTypeOf<NameOf<typeof ferrobaseSchema.users>>().toEqualTypeOf<'users'>()
    })

    it('is still assignable to a CollectionHandle with no type arguments', () => {
        expectTypeOf<Notes>().toExtend<CollectionHandle>()
    })
})

describe('ExpandPath', () => {
    it('is the exact union of the paths of a small schema', () => {
        const small = defineSchema({ a: collection({ fields: { b: relation('b') } }), b: collection({ fields: { x: text() } }) })
        expectTypeOf<ExpandPath<typeof small.a>>().toEqualTypeOf<'b' | 'b.a_via_b' | 'b.a_via_b.b'>()
        expectTypeOf<ExpandPath<typeof small.b>>().toEqualTypeOf<'a_via_b' | 'a_via_b.b' | 'a_via_b.b.a_via_b'>()
    })

    it('accepts forward and back segments and their compositions to depth 3', () => {
        typeOnly(() => {
            paths(schema.notes, 'author', 'owner', 'parent', 'comments_via_note', 'notes_via_parent')
            paths(schema.notes, 'comments_via_note.author', 'comments_via_note.editor', 'comments_via_note.note')
            paths(schema.notes, 'author.notes_via_author', 'author.comments_via_editor', 'parent.parent.parent')
            paths(schema.notes, 'comments_via_note.author.notes_via_author', 'parent.notes_via_parent.comments_via_note')
            paths(schema.authors, 'notes_via_author', 'comments_via_author', 'comments_via_editor', 'notes_via_author.owner')
            paths(schema.comments, 'note', 'author', 'editor', 'note.owner', 'note.comments_via_note.editor')
        })
    })

    it('refuses an unknown segment, a field that is not a relation, a link with a read rule and depth 4', () => {
        typeOnly(() => {
            // @ts-expect-error notes has no field nope
            paths(schema.notes, 'nope')
            // @ts-expect-error title is not a relation
            paths(schema.notes, 'title')
            // @ts-expect-error reviewer has a read rule
            paths(schema.notes, 'reviewer')
            // @ts-expect-error notes.reviewer has a read rule
            paths(schema.authors, 'notes_via_reviewer')
            // @ts-expect-error salary is not a relation (and has a read rule)
            paths(schema.authors, 'salary')
            // @ts-expect-error an unknown segment after a valid one
            paths(schema.notes, 'author.nope')
            // @ts-expect-error a path ends with no dot
            paths(schema.notes, 'author.')
            // @ts-expect-error four segments
            paths(schema.notes, 'comments_via_note.note.comments_via_note.note')
            // @ts-expect-error four segments of a self relation
            paths(schema.notes, 'parent.parent.parent.parent')
        })
    })

    it('refuses a back-relation whose field targets another collection', () => {
        typeOnly(() => {
            // @ts-expect-error comments.author targets authors, not notes
            paths(schema.notes, 'comments_via_author')
            // @ts-expect-error comments.note targets notes, not authors
            paths(schema.authors, 'comments_via_note')
            // @ts-expect-error notes has no field body
            paths(schema.comments, 'notes_via_body')
        })
    })

    it('stops at a core collection: core has only its own relations and no back-relation into a package', () => {
        // `group_members.user` and `app_passwords.user` are relations inside core, so `users` has those
        // back-relations (and what is behind them).
        expectTypeOf<'group_members_via_user'>().toExtend<ExpandPath<typeof ferrobaseSchema.users>>()
        expectTypeOf<'app_passwords_via_user'>().toExtend<ExpandPath<typeof ferrobaseSchema.users>>()
        expectTypeOf<'user'>().toExtend<ExpandPath<typeof ferrobaseSchema.app_passwords>>()
        typeOnly(() => {
            // @ts-expect-error users is core: a back-relation from it cannot name a package collection
            paths(schema.notes, 'owner.notes_via_owner')
        })
    })

    it('gives no path to a handle whose name and schema the types do not know', () => {
        expectTypeOf<ExpandPath<CollectionHandle>>().toEqualTypeOf<never>()
    })

    it('stays fast for 50 collections: with no relations, and with 100 links', () => {
        type AllPaths<H> = { [K in keyof H]: H[K] extends CollectionHandle ? ExpandPath<H[K]> : never }[keyof H]
        expectTypeOf<AllPaths<typeof big.collections>>().toEqualTypeOf<never>()
        expectTypeOf<AllPaths<typeof links.collections>>().toExtend<string>()
        typeOnly(() => {
            paths(links.c0, 'a', 'b', 'c49_via_a', 'c43_via_b', 'a.a.a', 'c49_via_a.c48_via_a.b', 'b.c0_via_b.a')
            // @ts-expect-error four segments
            paths(links.c0, 'a.a.a.a')
            // @ts-expect-error c1.a targets c2, not c0
            paths(links.c0, 'c1_via_a')
        })
    })

    it('is not assignable from the paths of another collection', () => {
        expectTypeOf<ExpandPath<Notes>>().not.toExtend<ExpandPath<Comments>>()
        expectTypeOf<ExpandPath<Authors>>().not.toExtend<ExpandPath<Notes>>()
        typeOnly(() => {
            const fromNotes: ExpandPath<Notes> = 'comments_via_note'
            // @ts-expect-error a path of notes is not a path of comments
            paths(schema.comments, fromNotes)
        })
    })
})
