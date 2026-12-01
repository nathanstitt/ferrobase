import { useParams } from 'one'
import { Text } from 'react-native'

export default function NotePage() {
    const { id } = useParams<{ id: string }>()
    return <Text>MARKER_NOTE_PAGE id={id}</Text>
}
