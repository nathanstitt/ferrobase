// A live query of @tanstack/react-db on a device (G47). The app imports @tanstack/db through the tsconfig alias to the
// package directory (tsconfig.json), and @tanstack/react-db imports it bare. With two copies of @tanstack/db in the
// bundle, react-db's `instanceof CollectionImpl` fails for the app's collection and the query throws InvalidSourceError
// (the release bundle has no English text: it shows coded message 44): the page then shows `live:err` and logs
// `[fixture-live] err <message>`. With one copy it shows `live:2`, the two rows of the collection.
import { createCollection, localOnlyCollectionOptions } from '@tanstack/db'
import { useLiveQuery } from '@tanstack/react-db'
import { Component, type ReactNode } from 'react'
import { Text, View } from 'react-native'

type Row = { id: number }

const rows = createCollection(
    localOnlyCollectionOptions<Row, number>({
        id: 'g47',
        getKey: (row) => row.id,
        initialData: [{ id: 1 }, { id: 2 }],
    })
)

class Probe extends Component<{ children: ReactNode }, { error?: string }> {
    state: { error?: string } = {}
    static getDerivedStateFromError(error: Error) {
        return { error: String(error?.message ?? error) }
    }
    componentDidCatch(error: Error) {
        console.error(`[fixture-live] err ${error?.message}`)
    }
    render() {
        if (this.state.error) return <Text testID="live-count">live:err</Text>
        return this.props.children
    }
}

function Count() {
    const { data } = useLiveQuery((q) => q.from({ n: rows }))
    return <Text testID="live-count">{`live:${data.length}`}</Text>
}

export default function LiveScreen() {
    return (
        <View nativeID="MARKER_LIVE" style={{ flex: 1, alignItems: 'center', justifyContent: 'center' }}>
            <Probe>
                <Count />
            </Probe>
        </View>
    )
}
