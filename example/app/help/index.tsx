import { helpTopics, searchHelpTopics, visibleHelpTopics } from '@ferrobase/client/packages'
import packages from 'ferrobase:packages'
import type { PackageHelpTopic } from 'ferrobase:packages'
import { Link } from 'one'
import { Suspense, use, useState } from 'react'
import { StyleSheet, Text, TextInput, View } from 'react-native'
import { useDb } from '../../lib/db'

const allTopics = helpTopics(packages)

/** The page of a topic: `/help/<package>/<topic>`. */
function topicHref(topic: PackageHelpTopic): string {
    const name = topic.id.slice(0, topic.id.indexOf(':'))
    return `/help/${name}/${topic.topic}`
}

function TopicRow({ topic }: { topic: PackageHelpTopic }) {
    return (
        <Link href={topicHref(topic)} testID={`help-topic-${topic.id}`} style={styles.row}>
            <Text style={styles.title}>{topic.title}</Text>
            <Text> — {topic.summary}</Text>
        </Link>
    )
}

// The topics that the server's conditions do not hide, ranked by the search text. The list waits for the server's
// help values, so a hidden topic never shows for a moment.
function TopicList({ query }: { query: string }) {
    const { conditions } = use(useDb().loadHelpValues())
    const results = searchHelpTopics(visibleHelpTopics(allTopics, conditions), query)
    const rows = results.map(({ topic }) => <TopicRow key={topic.id} topic={topic} />)
    return <View testID="help-topics">{rows}</View>
}

export default function HelpHub() {
    const [query, setQuery] = useState('')
    return (
        <View style={styles.screen}>
            <Text style={styles.heading}>Help</Text>
            <TextInput style={styles.input} value={query} onChangeText={setQuery} placeholder="Search help" testID="help-search" />
            <Suspense fallback={<Text>Loading</Text>}>
                <TopicList query={query} />
            </Suspense>
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8, maxWidth: 640 },
    heading: { fontSize: 24, fontWeight: '600' },
    input: { borderWidth: 1, borderColor: '#999', padding: 8 },
    row: { paddingVertical: 4 },
    title: { fontWeight: '600' },
})
