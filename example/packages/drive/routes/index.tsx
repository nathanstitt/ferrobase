import { useFerrobase, useFerrobaseCollection } from '@ferrobase/client/react'
import { isNull, useLiveQuery } from '@tanstack/react-db'
import { useEffect, useState } from 'react'
import { StyleSheet, Text, View } from 'react-native'
import schema from '../schema'

// The mount `/drive`: the rows of `drive/items` that the user reads and that are not in the trash, with no actions. A
// DAV client (Finder, DAVx5) sees the same rows at `/drive` (DAV spec section 22, the manual check of section 23.5).
// A row that is in a trashed folder has a mark of its own (the `beforeCommit` hook of the package), so it is left out too.
function useItems() {
    const items = useFerrobaseCollection({ package: 'drive', collection: schema.items })
    const { data } = useLiveQuery((query) =>
        query
            .from({ item: items })
            .where(({ item }) => isNull(item.trashed_at))
            .orderBy(({ item }) => item.name)
            .select(({ item }) => ({ id: item.id, name: item.name, folder: item.is_folder, file: item.file }))
    )
    return data
}

// The size of each file, from the server function `drive.sizes`: a row holds only the id of its file.
function useSizes(ids: string[]): Record<string, number> {
    const { connection } = useFerrobase()
    const [sizes, setSizes] = useState<Record<string, number>>({})
    const key = ids.join(',')
    useEffect(() => {
        if (key === '') return
        let current = true
        connection.call('drive.sizes', { ids: key.split(',') }).then(
            (answer) => {
                if (current) setSizes(answer as Record<string, number>)
            },
            () => {
                // A screen with no sizes still lists the rows.
            }
        )
        return () => {
            current = false
        }
    }, [connection, key])
    return sizes
}

function kindOf(folder: boolean, size: number | undefined): string {
    if (folder) return 'Folder'
    return size === undefined ? 'File' : `${size} bytes`
}

export default function DriveIndex() {
    const items = useItems()
    const sizes = useSizes(items.filter((item) => item.file != null).map((item) => item.id))
    const rows = items.map((item) => ({ id: item.id, name: item.name, kind: kindOf(item.folder, sizes[item.id]) }))
    return (
        <View style={styles.screen} testID="drive-items">
            <Text style={styles.heading}>Drive</Text>
            {rows.map((row) => (
                <View key={row.id} style={styles.row} testID={`drive-item-${row.id}`}>
                    <Text>{row.name}</Text>
                    <Text>{row.kind}</Text>
                </View>
            ))}
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
    row: { flexDirection: 'row', justifyContent: 'space-between' },
})
