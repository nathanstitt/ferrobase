// The publish of an export (spec 2d section 16.2): a slow export never overwrites a newer one.

/** The row that an export is published to, inside one transaction. */
export interface ExportRow {
    /** The sequence of the export that the row holds: `null` with no export, `undefined` with no row. */
    exportSeq(): Promise<number | null | undefined>
    /** Makes the new file the export of the row. */
    write(): Promise<void>
}

export interface ExportStore {
    transaction(run: (row: ExportRow) => Promise<boolean>): Promise<boolean>
    /** Deletes the new file: it is not used. */
    drop(): Promise<void>
}

/** Publishes the new export of the document sequence `seq`, or drops it. */
export async function publishExport(store: ExportStore, seq: number): Promise<void> {
    // One transaction, so that no other export publishes between the read and the write.
    const written = await store.transaction(async (row) => {
        const held = await row.exportSeq()
        if (held === undefined || (held !== null && held > seq)) return false
        await row.write()
        return true
    })
    // A delete of a file does not work in a transaction.
    if (!written) await store.drop()
}
