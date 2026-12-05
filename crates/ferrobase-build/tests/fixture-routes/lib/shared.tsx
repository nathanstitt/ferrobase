import { Text } from 'react-native'

// Not a route (it is outside app/): two routes import it, so it goes to a shared chunk.
export function Shared() {
    return <Text>MARKER_SHARED_COMPONENT</Text>
}
