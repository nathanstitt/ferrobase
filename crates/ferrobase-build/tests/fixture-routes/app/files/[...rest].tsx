import { useParams } from 'one'
import { Text } from 'react-native'

export default function FilesPage() {
    const { rest } = useParams<{ rest: string[] }>()
    return <Text>MARKER_FILES_PAGE rest={[rest ?? []].flat().join('/')}</Text>
}
