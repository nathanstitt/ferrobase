import { useFerrobase, useFerrobaseCollection } from '@ferrobase/client/react'
import { useLiveQuery } from '@tanstack/react-db'
import { useEffect, useState } from 'react'
import { Pressable, StyleSheet, Text, View } from 'react-native'
// A module of the required peer `notes`, from the `exports` of its `package.json` (spec 14.4).
import { normalizeEmoji } from '@ferrobase-example/notes/lib/emoji/normalize'
import schema from '../schema'

// The reaction of the screen, in the canonical form of `notes`: a reaction to a file and to a note have one form.
const REACTION = normalizeEmoji('❤') ?? ''

/** The `trashed_at` of a row of a DAV COPY that is not done (DAV spec 13.2): 1 ms after the epoch, not a trash. */
const DAV_STAGING_MARK = 1

// The mount `/drive`: the rows of `drive/items` that the user reads. The list shows the rows that are not in the trash,
// with a button that moves a row to the trash. The trash shows each row that went to the trash on its own (not a row that
// went with its folder), with a button that restores it and the rows that went with it. A DAV client (Finder, DAVx5) sees
// the same rows at `/drive` (DAV spec section 22, the manual check of section 23.5). A row in a trashed folder has a mark
// of its own (the `beforeCommit` hook of the package), so the list leaves it out too.
function useItems() {
    const items = useFerrobaseCollection({ package: 'drive', collection: schema.items })
    const { data } = useLiveQuery((query) =>
        query
            .from({ item: items })
            .orderBy(({ item }) => item.name)
            .select(({ item }) => ({ id: item.id, name: item.name, folder: item.is_folder, file: item.file, parent: item.parent, trashedAt: item.trashed_at }))
    )
    // A write sets the mark of one row; the server marks the rows below a folder (plan dav-2, ruling 13).
    const setMark = (id: string, mark: number | null) => {
        items
            .update(id, (draft) => {
                draft.trashed_at = mark
            })
            .when('settled')
            .catch((error: unknown) => console.warn('drive: the trash write failed', error))
    }
    return { rows: data, setMark }
}

// The size of each file, from the server function `drive.sizes`: a row holds only the id of its file. New bytes of a row
// are a new file id, so the key of the effect is each row id with its file id: a change of the bytes asks again.
function useSizes(files: { id: string; file: string }[]): Record<string, number> {
    const { connection } = useFerrobase()
    const [sizes, setSizes] = useState<Record<string, number>>({})
    const key = files.map((row) => `${row.id}:${row.file}`).join(',')
    useEffect(() => {
        if (key === '') return
        let current = true
        const ids = key.split(',').map((pair) => pair.split(':')[0])
        connection.call('drive.sizes', { ids }).then(
            (answer) => {
                if (current) setSizes(answer as Record<string, number>)
            },
            (error: unknown) => {
                // The screen still lists the rows, with no sizes; the log says why.
                console.warn('drive.sizes failed; the screen shows no sizes', error)
            }
        )
        return () => {
            current = false
        }
    }, [connection, key])
    return sizes
}

function RestoreButton(props: { isVisible: boolean; onPress: () => void }) {
    if (!props.isVisible) return <Text testID="drive-restore-with-folder">Comes back with its folder</Text>
    return (
        <Pressable onPress={props.onPress} testID="drive-restore">
            <Text>Restore</Text>
        </Pressable>
    )
}

function kindOf(folder: boolean, size: number | undefined): string {
    if (folder) return 'Folder'
    return size === undefined ? 'File' : `${size} bytes`
}

export default function DriveIndex() {
    const { rows, setMark } = useItems()
    const live = rows.filter((row) => row.trashedAt == null)
    const sizes = useSizes(live.flatMap((row) => (row.file == null ? [] : [{ id: row.id, file: row.file }])))
    // A row that went with its folder has the folder's mark; only a row whose parent has another mark is shown.
    const markOf = new Map(rows.map((row) => [row.id, row.trashedAt ?? null]))
    // A row whose folder is in the trash too comes back with the folder, not on its own: it has no Restore button. A row of
    // a DAV COPY that is not done has the staging mark (1 ms after the epoch): it is not in the trash, so it is not shown.
    const trashed = rows
        .filter((row) => row.trashedAt != null && row.trashedAt !== DAV_STAGING_MARK)
        .filter((row) => row.parent == null || markOf.get(row.parent) !== row.trashedAt)
        .map((row) => ({ ...row, canRestore: row.parent == null || markOf.get(row.parent) == null }))
    return (
        <View style={styles.screen} testID="drive-items">
            <Text style={styles.heading}>Drive</Text>
            <Text testID="drive-reaction">{REACTION}</Text>
            {live.map((row) => (
                <View key={row.id} style={styles.row} testID="drive-item">
                    <Text>{row.name}</Text>
                    <Text testID="drive-kind">{kindOf(row.folder, sizes[row.id])}</Text>
                    <Pressable onPress={() => setMark(row.id, Date.now())} testID="drive-trash">
                        <Text>Move to trash</Text>
                    </Pressable>
                </View>
            ))}
            <Text style={styles.heading}>Trash</Text>
            {trashed.map((row) => (
                <View key={row.id} style={styles.row} testID="drive-trashed">
                    <Text>{row.name}</Text>
                    <RestoreButton isVisible={row.canRestore} onPress={() => setMark(row.id, null)} />
                </View>
            ))}
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
    row: { flexDirection: 'row', justifyContent: 'space-between', gap: 8 },
})
