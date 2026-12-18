import { findHelpTopic } from '@ferrobase/client/packages'
import packages from 'ferrobase:packages'
import { useParams } from 'one'
import { Suspense } from 'react'
import { StyleSheet, Text, View } from 'react-native'
import { HelpView } from '../../../lib/help-view'

function MissingTopic() {
    return (
        <View style={styles.screen} testID="help-missing">
            <Text>No help topic has this name.</Text>
        </View>
    )
}

// A topic by its link: also a topic that the server's conditions hide from the hub (ruling 29).
export default function HelpTopicPage() {
    const params = useParams<{ package: string; topic: string }>()
    const topic = findHelpTopic(packages, `${params.package ?? ''}:${params.topic ?? ''}`)
    if (topic === undefined) return <MissingTopic />
    return (
        <Suspense fallback={<Text style={styles.screen}>Loading</Text>}>
            <HelpView topic={topic} />
        </Suspense>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16 },
})
