import {
    helpLinkTarget,
    isApplePlatform,
    resolveHelpImage,
    substituteHelpTokens,
    translateShortcutGlyphs,
} from '@ferrobase/client/packages'
import type { HelpModule, PackageHelpTopic } from 'ferrobase:packages'
import { Link } from 'one'
import { use } from 'react'
import { Image, type ImageSourcePropType, Platform, StyleSheet, Text, View } from 'react-native'
import { serverUrl } from './auth'
import { useDb } from './db'

// The server's host for `{{server-host}}`: the page's own host on the web, the server's host on native.
const serverHost = new URL(serverUrl).host
const apple = isApplePlatform(Platform.OS, globalThis.navigator?.userAgent ?? null)

// The module of each topic, loaded one time: `use` needs the same promise at each render of a topic.
const loaded = new WeakMap<PackageHelpTopic, Promise<HelpModule>>()

function loadTopic(topic: PackageHelpTopic): Promise<HelpModule> {
    let module = loaded.get(topic)
    if (module === undefined) {
        module = topic.load()
        loaded.set(topic, module)
    }
    return module
}

const IMAGE = /!\[[^\]]*\]\(([^)\s]+)[^)]*\)/g
const LINK = /(?<!!)\[([^\]]*)\]\(([^)\s]+)\)/g

interface HelpLinkItem {
    readonly id: string
    readonly label: string
    readonly href: string
}

/** The `help://` links of a body, each with the page of its topic. */
function helpLinks(body: string): HelpLinkItem[] {
    const links: HelpLinkItem[] = []
    for (const [, label = '', href = ''] of body.matchAll(LINK)) {
        const id = helpLinkTarget(href)
        if (id === null) continue
        const [name, topic] = id.split(':')
        links.push({ id, label, href: `/help/${name}/${topic}` })
    }
    return links
}

// A web build gives an image as a URL, a native build as an asset id.
function imageSource(asset: string | number): ImageSourcePropType {
    return typeof asset === 'number' ? asset : { uri: asset }
}

function HelpImage({ source, index }: { source: ImageSourcePropType; index: number }) {
    return <Image testID={`help-image-${index}`} source={source} style={styles.image} />
}

function HelpLink({ link }: { link: HelpLinkItem }) {
    return (
        <Link href={link.href} testID={`help-link-${link.id}`}>
            <Text style={styles.link}>{link.label}</Text>
        </Link>
    )
}

/** The body of `topic`: the text with its tokens and glyphs, its images, and its links to other topics. */
export function HelpView({ topic }: { topic: PackageHelpTopic }) {
    const module = use(loadTopic(topic))
    const values = use(useDb().loadHelpValues())
    const body = translateShortcutGlyphs(substituteHelpTokens(module.default, { serverHost, tokens: values.tokens }), apple)
    const images = [...body.matchAll(IMAGE)].map(([, ref = ''], index) => (
        <HelpImage key={`${index}:${ref}`} index={index} source={imageSource(resolveHelpImage(module.images, ref, 'light'))} />
    ))
    // A body can link one topic more than one time: the key holds the place of the link.
    const links = helpLinks(body).map((link, index) => <HelpLink key={`${index}:${link.id}`} link={link} />)
    return (
        <View style={styles.view}>
            <Text style={styles.title} testID="help-title">
                {topic.title}
            </Text>
            <Text testID="help-body">{body}</Text>
            {images}
            {links}
        </View>
    )
}

const styles = StyleSheet.create({
    view: { padding: 16, gap: 12 },
    title: { fontSize: 20, fontWeight: '600' },
    image: { width: 64, height: 64 },
    link: { textDecorationLine: 'underline' },
})
