// Expand on the client (2b spec sections 6 and 11): the nodes of an expand list. Each node is a key set of the
// connection (see filing.ts): the rows of a level file their link values into the key set of each child node.

import { FerrobaseError } from './protocol.ts'
import { type CompiledCollection, ferrobaseTables } from './schema.ts'

/** One node of an expand list: the related rows of one path, which go into the node's own collection. */
export interface PlanNode {
    /** The path of the node, for example `comments_via_note.author`. */
    readonly path: string
    /** The address of the collection that holds the node's rows. */
    readonly collection: string
    /** The node of the path's prefix; null for a node of depth 1, whose parent is the root. */
    readonly parent: PlanNode | null
    /** `forward`: `field` is a relation field of the parent's collection. `back`: `field` is the relation field of this node's collection that points to the parent. */
    readonly link: { kind: 'forward' | 'back'; field: string }
}

function invalidExpand(message: string): FerrobaseError {
    return new FerrobaseError('invalid_expand', message)
}

/** The package of an address (`notes` of `notes/notes`); null for a core collection. */
function packageOf(address: string): string | null {
    const slash = address.indexOf('/')
    return slash < 0 ? null : address.slice(0, slash)
}

const CORE_NAMES: ReadonlySet<string> = new Set(Object.keys(ferrobaseTables))

/**
 * The address of the target of a relation of the collection at `from`: a collection of the same package, or a
 * core collection (`users`) when the package has no registered collection of that name.
 */
function targetAddress(from: string, target: string, schemaOf: (address: string) => CompiledCollection | undefined): string {
    const own = packageOf(from)
    if (own === null) {
        return target
    }
    const candidate = `${own}/${target}`
    return schemaOf(candidate) === undefined && CORE_NAMES.has(target) ? target : candidate
}

interface Step {
    collection: string
    link: { kind: 'forward' | 'back'; field: string }
}

/** Reads one segment against the collection `from`: a forward relation field, or `<child>_via_<field>`. */
function readSegment(segment: string, path: string, from: string, definition: CompiledCollection, schemaOf: (address: string) => CompiledCollection | undefined): Step {
    const field = definition.fields[segment]
    if (field?.type === 'relation') {
        return { collection: targetAddress(from, field.target, schemaOf), link: { kind: 'forward', field: segment } }
    }
    const split = segment.lastIndexOf('_via_')
    const child = split > 0 ? segment.slice(0, split) : ''
    const childField = split > 0 ? segment.slice(split + '_via_'.length) : ''
    if (child === '' || childField === '') {
        throw invalidExpand(`The segment "${segment}" of the expand path "${path}" is no relation field of "${from}" and no <collection>_via_<field>`)
    }
    const own = packageOf(from)
    const address = own === null ? child : `${own}/${child}`
    const childDefinition = schemaOf(address)
    if (childDefinition === undefined) {
        throw unregistered(address, path)
    }
    const link = childDefinition.fields[childField]
    if (link?.type !== 'relation' || targetAddress(address, link.target, schemaOf) !== from) {
        throw invalidExpand(`The segment "${segment}" of the expand path "${path}": "${childField}" is no relation field of "${address}" that points to "${from}"`)
    }
    return { collection: address, link: { kind: 'back', field: childField } }
}

function unregistered(address: string, path: string): FerrobaseError {
    return new FerrobaseError(
        'unregistered_collection',
        `The expand path "${path}" needs the collection "${address}", which is not registered on this connection: make it with createFerrobaseCollection`
    )
}

/**
 * The client's copy of the server's plan of an expand list (2b spec section 6.2): one node for each distinct
 * prefix of each path, breadth-first (by depth, then in the order of first appearance), as the server sends
 * them. `schemaOf` gives the definition of a registered collection by its address. Throws a `FerrobaseError`:
 * `unregistered_collection` when a path goes through a collection that `schemaOf` does not know (the message
 * names the address and the path), `invalid_expand` for a segment that names no relation.
 */
export function expandNodes(
    paths: readonly string[],
    root: CompiledCollection & { address: string },
    schemaOf: (address: string) => CompiledCollection | undefined
): PlanNode[] {
    const prefixes: string[][] = []
    for (const path of paths) {
        const segments = path.split('.')
        if (segments.some((segment) => segment === '')) {
            throw invalidExpand(`The expand path "${path}" has an empty segment`)
        }
        segments.forEach((_, index) => {
            const depthList = prefixes[index] ?? []
            prefixes[index] = depthList
            const prefix = segments.slice(0, index + 1).join('.')
            if (!depthList.includes(prefix)) {
                depthList.push(prefix)
            }
        })
    }
    const byPath = new Map<string, PlanNode>()
    const nodes: PlanNode[] = []
    for (const level of prefixes) {
        for (const path of level) {
            const dot = path.lastIndexOf('.')
            const parent = dot < 0 ? null : (byPath.get(path.slice(0, dot)) ?? null)
            const from = parent === null ? root.address : parent.collection
            const definition = parent === null ? root : schemaOf(from)
            if (definition === undefined) {
                throw unregistered(from, path)
            }
            const step = readSegment(path.slice(dot + 1), path, from, definition, schemaOf)
            if (schemaOf(step.collection) === undefined) {
                throw unregistered(step.collection, path)
            }
            const node: PlanNode = { path, collection: step.collection, parent, link: step.link }
            byPath.set(path, node)
            nodes.push(node)
        }
    }
    return nodes
}

/** The paths below a node, without the node's path: `['user']` for the node `author` of `['author', 'author.user']`. */
export function restPaths(paths: readonly string[], nodePath: string): string[] {
    const prefix = `${nodePath}.`
    return [...new Set(paths.filter((path) => path.startsWith(prefix)).map((path) => path.slice(prefix.length)))].sort()
}
