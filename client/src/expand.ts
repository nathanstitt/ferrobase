// Expand on the client (2b spec section 7): the nodes of an expand list, the mirror of the server's expansion
// (section 7.3), and the filing of the expanded rows into their own collections under holders (section 7.2).

import type { IR, LoadSubsetOptions } from '@tanstack/db'
import { type ExpandedNode, FerrobaseError, type Row, type Scalar } from './protocol.ts'

/**
 * A live change of an expanded node, in the form of the old node frames of pull request 7. Protocol 4 has no
 * node frames, so nothing makes one now; the mirror that reads it goes in Task 9.
 */
export type ExpandedChange =
    | { path: string; event: 'insert' | 'update'; row: Row }
    | { path: string; event: 'delete'; id: string }
    | { path: string; event: 'cap'; parent: string; capped: boolean }
import type { FiledTarget, Registry } from './registry.ts'
import type { CollectionWrite, SubsetRows } from './subset-rows.ts'
import { core, type CompiledCollection } from './schema.ts'

/**
 * One node of the expansion of a subscription: the related rows of one path, which the adapter files into the
 * node's own collection under the holder `holder`. The sets are the client's mirror of the server's node,
 * kept from the frames alone (2b spec section 7.3).
 */
export interface NodeMirror {
    /** The path of the node, for example `comments_via_note.author`. */
    readonly path: string
    /** The address of the collection that holds the node's rows. */
    readonly collection: string
    /** The node of the path's prefix; null for a node of depth 1, whose parent is the subscription's root. */
    readonly parent: NodeMirror | null
    /** `forward`: `field` is a relation field of the parent's collection. `back`: `field` is the relation field of this node's collection that points to the parent. */
    readonly link: { kind: 'forward' | 'back'; field: string }
    /** The holder name of the node's rows in its collection: `x:<root address>:<owner>:<path>`. */
    readonly holder: string
    /** Forward: each link value of the parent's rows, with the count of parent rows that hold it. Empty for a back node. */
    keys: Map<string, number>
    /** The ids of the node's own rows (its members), which the node's holder holds in the target's store. */
    readonly members: Set<string>
    /** Back: the ids of the parent's rows. Empty for a forward node. */
    parents: Set<string>
    /** Back: the parents with more children than the node holds (the server's cap). */
    capped: Set<string>
    /** The node's subscription has applied its newest snapshot and has no failure: its rows are complete. */
    live: boolean
    /**
     * The node is not live only because its subscription asked for a fresh snapshot (a refresh), which will come:
     * the loads that borrow from it keep their loans until the snapshot applies, and are checked then.
     */
    waiting: boolean
}

/**
 * The mirror of the expansion of one subscription. `links` holds, for each forward node (by its path), the link
 * value of each row of the node's parent level (by id; null for a null link). `members` holds the ids of the rows
 * of each level: `''` for the root (the subscription's own rows), else the node's path.
 */
export interface ExpandMirror {
    readonly nodes: NodeMirror[]
    links: Map<string, Map<string, string | null>>
    members: Map<string, Set<string>>
}

function invalidExpand(message: string): FerrobaseError {
    return new FerrobaseError('invalid_expand', message)
}

/** The package of an address (`notes` of `notes/notes`); null for a core collection. */
function packageOf(address: string): string | null {
    const slash = address.indexOf('/')
    return slash < 0 ? null : address.slice(0, slash)
}

const CORE_NAMES: ReadonlySet<string> = new Set(Object.keys(core))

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
 * them. `schemaOf` gives the definition of a registered collection by its address. `owner` names the root's
 * subset in each node's holder (`x:<root address>:<owner>:<path>`). Throws a `FerrobaseError`:
 * `unregistered_collection` when a path goes through a collection that `schemaOf` does not know (the message
 * names the address and the path), `invalid_expand` for a segment that names no relation.
 */
export function expandNodes(
    paths: readonly string[],
    root: CompiledCollection & { address: string },
    schemaOf: (address: string) => CompiledCollection | undefined,
    owner = ''
): NodeMirror[] {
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
    const byPath = new Map<string, NodeMirror>()
    const nodes: NodeMirror[] = []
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
            const node: NodeMirror = {
                path,
                collection: step.collection,
                parent,
                link: step.link,
                holder: `x:${root.address}:${owner}:${path}`,
                keys: new Map(),
                members: new Set(),
                parents: new Set(),
                capped: new Set(),
                live: false,
                waiting: false,
            }
            byPath.set(path, node)
            nodes.push(node)
        }
    }
    return nodes
}

/** The field and the values that a load asks for: `inArray(field, values)`, or `eq(field, value)` as one value. */
export interface Cover {
    field: string
    values: Scalar[]
}

function isScalar(value: unknown): value is Scalar {
    return value === null || typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean'
}

// `inArray(field, [literals])` or `eq(field, literal)` (either order of `eq`'s operands), else null.
function coverOfTerm(node: IR.BasicExpression): Cover | null {
    if (node.type !== 'func' || node.args.length !== 2) {
        return null
    }
    const [first, second] = node.args
    if (node.name === 'in') {
        const values: unknown = second?.type === 'val' ? second.value : undefined
        const field = first?.type === 'ref' && first.path.length === 1 ? first.path[0] : undefined
        if (field === undefined || !Array.isArray(values) || !values.every(isScalar)) {
            return null
        }
        return { field, values: [...values] }
    }
    if (node.name === 'eq') {
        for (const [left, right] of [
            [first, second],
            [second, first],
        ]) {
            const field = left?.type === 'ref' && left.path.length === 1 ? left.path[0] : undefined
            if (field !== undefined && right?.type === 'val' && isScalar(right.value)) {
                return { field, values: [right.value] }
            }
        }
    }
    return null
}

/** The `inArray(field, values)` or `eq(field, value)` of a load's `where`, alone or as a conjunct of its top `and`; null for a load with a limit, an offset or a cursor, or with no such conjunct. */
export function coverOf(options: LoadSubsetOptions): Cover | null {
    const where = options.where
    if (options.limit !== undefined || (options.offset !== undefined && options.offset !== 0) || options.cursor || where === undefined) {
        return null
    }
    const terms = where.type === 'func' && where.name === 'and' ? where.args : [where]
    for (const term of terms) {
        const cover = coverOfTerm(term)
        if (cover !== null) {
            return cover
        }
    }
    return null
}

/**
 * True when the node holds every row that the server would select for the cover (2b spec section 7.4): the node is
 * live, the cover has at least one value, and every value is a string that is, for a forward node on `id`, one of
 * its keys, or for a back node on its link field, one of its parents that is not capped.
 */
export function nodeCovers(node: NodeMirror, cover: Cover): boolean {
    if (!node.live || cover.values.length === 0) {
        return false
    }
    if (node.link.kind === 'forward') {
        // A key: the node holds its row when the user may read one. A member: the node holds the row, and keeps it
        // current while it is a member (its parent row can come later in the same commit, or from another subscription).
        return cover.field === 'id' && cover.values.every((value) => typeof value === 'string' && (node.keys.has(value) || node.members.has(value)))
    }
    return cover.field === node.link.field && cover.values.every((value) => typeof value === 'string' && node.parents.has(value) && !node.capped.has(value))
}

/** The live node that covers the load: forward on `id` with every value a key, or back on its field with every value a parent that is not capped; null when none. */
export function coveringNode(cover: Cover, nodes: ReadonlySet<NodeMirror>): NodeMirror | null {
    for (const node of nodes) {
        if (nodeCovers(node, cover)) {
            return node
        }
    }
    return null
}

function protocolError(message: string): FerrobaseError {
    return new FerrobaseError('invalid_message', message)
}

function linkValue(row: Row, field: string): string | null {
    const value = row[field]
    return typeof value === 'string' ? value : null
}

function count(keys: Map<string, number>, key: string, by: 1 | -1) {
    const next = (keys.get(key) ?? 0) + by
    if (next > 0) {
        keys.set(key, next)
    } else {
        keys.delete(key)
    }
}

/** The subscription's own collection, as an expansion files its root rows: the holder of the root rows and its store. */
export interface RootFiler {
    /** The address of the subscription's collection. */
    readonly address: string
    /** The holder name of the subscription's own rows in that collection. */
    readonly holder: string
    /** Runs `compute` on the collection's holder table and writes the result in one store transaction (as `FiledTarget.file`). */
    file(compute: (rows: SubsetRows) => CollectionWrite[]): Promise<void>
}

/** The holders of one collection in one subscription: the root's (level `''`) and the nodes' that file into it. */
interface CollectionGroup {
    file(compute: (rows: SubsetRows) => CollectionWrite[]): Promise<void>
    levels: { level: string; holder: string }[]
}

/**
 * The expansion of one subset with `expand`: its nodes and their mirror, the holds on the target collections,
 * and the filing of the subscription's rows into their collections under holders (2b spec section 7.2). Each
 * method that writes does so synchronously, through each collection's own sync; a store that throws makes the
 * method throw after that collection's holder table went back.
 *
 * Within one server answer a held row never leaves a store and comes back. A snapshot is applied for each
 * collection: first the upserts of every holder of the subscription in it (the collections that rows point to
 * first, the root's collection last), then the releases (the root's collection first). The deletes of a live
 * commit (of the root and of the nodes) wait for the commit's `commit` frame (`flushReleases`); an upsert of the
 * same row by the same holder in the meantime cancels its delete.
 */
export class Expansion {
    readonly mirror: ExpandMirror
    private readonly byPath: Map<string, NodeMirror>
    // The nodes whose parent is each level ('' for the root).
    private readonly children = new Map<string, NodeMirror[]>()
    private readonly targets = new Map<NodeMirror, FiledTarget>()
    private readonly endings: (() => void)[] = []
    // The collections of the subscription, the collections that rows point to first (deepest node first), the
    // root's collection last. A collection that the root and a node share (a self link) is one group.
    private readonly groups: CollectionGroup[] = []
    // The ids that each level ('' for the root) let go in the commit now, released at its `commit` frame.
    private readonly pending = new Map<string, Set<string>>()
    private released = false

    /**
     * `nodes` from `expandNodes`. Every node's collection must be registered. `root` files the subscription's own
     * rows. `onTargetCleanup` runs when the collection of a node is cleaned up while the expansion holds rows in it.
     * `lend` takes one reference on the subscription for a covered load of a node's target, and returns the function
     * that gives it back (2b spec section 7.4).
     */
    constructor(
        nodes: NodeMirror[],
        private readonly registry: Registry,
        onTargetCleanup: () => void,
        private readonly root: RootFiler,
        lend: () => () => void
    ) {
        this.mirror = { nodes, links: new Map(), members: new Map([['', new Set()]]) }
        this.byPath = new Map(nodes.map((node) => [node.path, node]))
        for (const node of nodes) {
            const target = registry.target(node.collection)
            if (target === undefined) {
                throw unregistered(node.collection, node.path)
            }
            this.targets.set(node, target)
            const level = node.parent?.path ?? ''
            this.children.set(level, [...(this.children.get(level) ?? []), node])
            this.mirror.members.set(node.path, node.members)
            if (node.link.kind === 'forward') {
                this.mirror.links.set(node.path, new Map())
            }
        }
        const byAddress = new Map<string, CollectionGroup>()
        const addTo = (address: string, file: CollectionGroup['file'], level: string, holder: string) => {
            let group = byAddress.get(address)
            if (group === undefined) {
                group = { file, levels: [] }
                byAddress.set(address, group)
                this.groups.push(group)
            }
            group.levels.push({ level, holder })
        }
        // The root's collection files through the subscription's own sync, also the rows of a node of a self link.
        addTo(root.address, (compute) => root.file(compute), '', root.holder)
        for (const node of [...nodes].reverse()) {
            addTo(node.collection, (compute) => this.targetOf(node).file(compute), node.path, node.holder)
        }
        // The root's collection is last: the collections that rows point to come first.
        this.groups.push(...this.groups.splice(0, 1))
        for (const node of nodes) {
            const target = this.targets.get(node)
            if (target) {
                let hold = { target, end: target.hold() }
                this.endings.push(
                    registry.track(node, () => {
                        // A collection of the address replaced the old one: the hold moves to the new one.
                        const current = registry.target(node.collection)
                        if (current !== undefined && current !== hold.target && !this.released) {
                            hold.end()
                            hold = { target: current, end: current.hold() }
                        }
                        onTargetCleanup()
                    }, lend)
                )
                this.endings.push(() => hold.end())
            }
        }
    }

    /**
     * Marks every node live (its rows complete) or not. `waiting`: not live only until the fresh snapshot that the
     * subscription asked for applies (its loans wait for it).
     */
    setLive(live: boolean, waiting = false) {
        for (const node of this.mirror.nodes) {
            node.live = live && !this.released
            node.waiting = !live && waiting && !this.released
        }
    }

    /**
     * Files a snapshot: the root rows and the rows of each node, each holder's rows becoming exactly its rows of
     * the snapshot. First one transaction of upserts for each collection, the collections that rows point to first
     * (so that a parent row never reaches a store before the rows that it points to); then one transaction of
     * releases for each collection, the root's collection first (so that a parent row never points to a row that
     * left). A row that moves from one holder to another never leaves its store. Releases that a live commit kept
     * back are dropped: the snapshot replaces them. Returns the receipts. Throws `invalid_message` when `expanded`
     * does not hold each node once, with its collection.
     *
     * The mirror is rebuilt and the nodes are marked `live` BEFORE the first write: a join or an include of a new
     * key asks its target for the rows inside the store commit of the parent rows (fact X5), and must find the key
     * covered then.
     */
    fileSnapshot(rows: Row[], expanded: ExpandedNode[] | undefined, live: boolean): Promise<void>[] {
        const entries = new Map((expanded ?? []).map((entry) => [entry.path, entry]))
        if (expanded === undefined || entries.size !== expanded.length || entries.size !== this.mirror.nodes.length) {
            throw protocolError(`The server sent a snapshot whose expanded nodes are not the ${this.mirror.nodes.length} nodes of the subscription`)
        }
        for (const node of this.mirror.nodes) {
            const entry = entries.get(node.path)
            if (entry === undefined || entry.collection !== node.collection) {
                throw protocolError(`The server sent a snapshot whose expanded node "${node.path}" is missing or not of "${node.collection}"`)
            }
        }
        this.pending.clear()
        this.rebuild(rows, expanded)
        this.setLive(live)
        const rowsOf = (level: string) => (level === '' ? rows : (entries.get(level)?.rows ?? []))
        const receipts: Promise<void>[] = []
        for (const group of this.groups) {
            receipts.push(group.file((held) => group.levels.flatMap(({ level, holder }) => held.upsertRows(holder, rowsOf(level)))))
        }
        for (const group of [...this.groups].reverse()) {
            receipts.push(
                group.file((held) => group.levels.flatMap(({ level, holder }) => held.retain(holder, new Set(rowsOf(level).map((row) => String(row.id))))))
            )
        }
        return receipts
    }

    /**
     * The `commit` frame of a live commit: the releases that its frames kept back are applied, one transaction for
     * each collection, the root's collection first. A row that got another holder in the meantime stays. When a
     * store throws, the other collections are still released, and the first error is thrown at the end.
     */
    flushReleases() {
        if (this.pending.size === 0) {
            return
        }
        const pending = new Map(this.pending)
        this.pending.clear()
        let failure: unknown = null
        for (const group of [...this.groups].reverse()) {
            const releases = group.levels.flatMap(({ level, holder }) => [...(pending.get(level) ?? [])].map((id) => ({ holder, id })))
            if (releases.length === 0) {
                continue
            }
            try {
                void group.file((held) => releases.flatMap(({ holder, id }) => held.applyDelete(holder, id)))
            } catch (error) {
                failure ??= error
            }
        }
        if (failure !== null) {
            throw failure
        }
    }

    /**
     * Tells the covered loads of the nodes' targets to check their cover again (after each frame of the
     * subscription): a load that lost its cover is promoted.
     */
    checkCovers() {
        this.registry.checkCovers(this.mirror.nodes)
    }

    // The mirror of a snapshot: rebuilt from the root rows and the nodes.
    private rebuild(rows: Row[], expanded: ExpandedNode[]) {
        for (const members of this.mirror.members.values()) {
            members.clear()
        }
        for (const links of this.mirror.links.values()) {
            links.clear()
        }
        for (const node of this.mirror.nodes) {
            node.keys.clear()
            node.parents.clear()
            node.capped.clear()
        }
        for (const row of rows) {
            this.setMember('', row)
        }
        const entries = new Map(expanded.map((entry) => [entry.path, entry]))
        for (const node of this.mirror.nodes) {
            for (const row of entries.get(node.path)?.rows ?? []) {
                this.setMember(node.path, row)
            }
        }
        for (const node of this.mirror.nodes) {
            if (node.link.kind === 'back') {
                for (const parent of entries.get(node.path)?.capped ?? []) {
                    node.capped.add(parent)
                }
            }
        }
    }

    /**
     * A root row is inserted or updated: a release of it that waits for the commit is dropped. Called BEFORE the row's
     * store write, so that a join load of its new link value, which runs inside that write, finds it covered.
     */
    rootUpsert(row: Row) {
        this.pending.get('')?.delete(String(row.id))
        this.setMember('', row)
    }

    /** A root row left the subscription: the mirror changes now; the row's release waits for the commit's `commit` frame. */
    rootDelete(id: string) {
        this.keepBack('', id)
        this.removeMember('', id)
    }

    /**
     * Applies a change of a node: an `insert` or `update` for the node's holder in its target, then the mirror; a
     * `delete` changes the mirror now, and its release waits for the commit's `commit` frame (`flushReleases`); a
     * `cap` changes the node's capped set (a `cap` for a forward node is `invalid_message`). Returns the store's
     * receipt. The node exists: the connection drops a frame whose path is not a node.
     */
    applyChange(change: ExpandedChange): Promise<void> {
        const node = this.byPath.get(change.path)
        if (node === undefined) {
            throw protocolError(`The server sent a change of the path "${change.path}", which is not a node of the subscription`)
        }
        switch (change.event) {
            case 'cap':
                if (node.link.kind !== 'back') {
                    throw protocolError(`The server sent a cap frame for the forward node "${node.path}"`)
                }
                if (change.capped) {
                    node.capped.add(change.parent)
                } else {
                    node.capped.delete(change.parent)
                }
                return Promise.resolve()
            case 'delete':
                this.keepBack(node.path, change.id)
                this.removeMember(node.path, change.id)
                return Promise.resolve()
            default: {
                const row = change.row
                this.pending.get(node.path)?.delete(String(row.id))
                // The mirror first: a join of the deeper node's new key runs inside the store write.
                this.setMember(node.path, row)
                return this.targetOf(node).file((held) => (change.event === 'insert' ? held.applyInsert(node.holder, row) : held.applyUpdate(node.holder, row)))
            }
        }
    }

    /**
     * The demand is over: each node lets its rows go (a row leaves a target when no holder of that target holds
     * it), the holds end, and the nodes leave the registry. Runs once. When a store throws, the other nodes are
     * still released, and the first error is thrown at the end.
     */
    release() {
        if (this.released) {
            return
        }
        this.released = true
        this.pending.clear()
        this.setLive(false)
        // No node covers a load now: each covered load is promoted before the rows leave.
        this.checkCovers()
        let failure: unknown = null
        for (const node of this.mirror.nodes) {
            try {
                void this.targetOf(node).file((held) => held.release(node.holder))
            } catch (error) {
                failure ??= error
            }
        }
        for (const end of this.endings.splice(0)) {
            end()
        }
        if (failure !== null) {
            throw failure
        }
    }

    private keepBack(level: string, id: string) {
        let ids = this.pending.get(level)
        if (ids === undefined) {
            ids = new Set()
            this.pending.set(level, ids)
        }
        ids.add(id)
    }

    // The collection registered for the node's address now (a hot reload can replace it), else the one at the load.
    private targetOf(node: NodeMirror): FiledTarget {
        const target = this.registry.target(node.collection) ?? this.targets.get(node)
        if (target === undefined) {
            throw unregistered(node.collection, node.path)
        }
        return target
    }

    // A row of a level is set: the keys of the forward children follow its link values, and it is a parent
    // of each back child.
    private setMember(level: string, row: Row) {
        const id = String(row.id)
        this.mirror.members.get(level)?.add(id)
        for (const child of this.children.get(level) ?? []) {
            if (child.link.kind === 'back') {
                child.parents.add(id)
                continue
            }
            const links = this.mirror.links.get(child.path)
            if (links === undefined) {
                continue
            }
            const value = linkValue(row, child.link.field)
            const old = links.get(id)
            if (!links.has(id) || old !== value) {
                if (old !== undefined && old !== null) {
                    count(child.keys, old, -1)
                }
                if (value !== null) {
                    count(child.keys, value, 1)
                }
                links.set(id, value)
            }
        }
    }

    // A row left its level: its keys go, it is no parent any more, and its capped mark goes with it.
    private removeMember(level: string, id: string) {
        this.mirror.members.get(level)?.delete(id)
        for (const child of this.children.get(level) ?? []) {
            if (child.link.kind === 'back') {
                child.parents.delete(id)
                child.capped.delete(id)
                continue
            }
            const links = this.mirror.links.get(child.path)
            const old = links?.get(id)
            if (old !== undefined && old !== null) {
                count(child.keys, old, -1)
            }
            links?.delete(id)
        }
    }
}
