import { useParams } from 'one'
import { Text, View } from 'react-native'
import schema from '../../packages/notes/schema'

// Imports the package's schema for its collection handle, as an app does for a collection.
export default function NotePage() {
    const { id } = useParams<{ id: string }>()
    return (
        <View>
            <Text>MARKER_NOTE_PAGE id={id}</Text>
            <Text>collection={schema.notes.name}</Text>
        </View>
    )
}
