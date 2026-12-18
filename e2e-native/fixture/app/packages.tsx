import { helpTopics, type NavigationEntry, navigation, resolveHelpImage, substituteHelpTokens } from '@ferrobase/client/packages'
import packages from 'ferrobase:packages'
import type { HelpModule } from 'ferrobase:packages'
import { Link } from 'one'
import { Suspense, use } from 'react'
import { Image, type ImageSourcePropType, Text, View } from 'react-native'
import { serverUrl } from '../lib/server-url'

// The client parts of the packages (flow packages): the nav entries of `ferrobase:packages` and the first help topic,
// with its image and its body after the token substitution. The fixture's package has one route, `hello`.
// A package with no routes has no href: it gets no link, as in the example's nav (example/lib/package-nav.tsx).
const entries = navigation(packages).filter((entry): entry is NavigationEntry & { href: string } => entry.href !== null)
const topic = helpTopics(packages)[0]
// Loaded when this page's module loads: `use` needs one promise for all renders.
const topicModule: Promise<HelpModule | null> = topic === undefined ? Promise.resolve(null) : topic.load()
// The host of the server as the device reaches it: the socket address without its scheme and path.
const serverHost = /^wss?:\/\/([^/]+)/.exec(serverUrl())?.[1] ?? null

// A native build gives an image as an asset id, a web build as a URL.
function imageSource(asset: string | number): ImageSourcePropType {
    return typeof asset === 'number' ? asset : { uri: asset }
}

// The body as one line: the image syntax out, each run of spaces and line ends one space.
function bodyLine(module: HelpModule): string {
    const body = substituteHelpTokens(module.default, { serverHost, tokens: {} })
    return body
        .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
        .replace(/\s+/g, ' ')
        .trim()
}

function FirstTopic() {
    const module = use(topicModule)
    if (module === null || topic === undefined) return <Text testID="help-none">no help topic</Text>
    const image = /!\[[^\]]*\]\(([^)\s]+)/.exec(module.default)?.[1] ?? ''
    const source = imageSource(resolveHelpImage(module.images, image, 'light'))
    return (
        <View style={{ alignItems: 'center', gap: 8 }}>
            <Text testID="help-title">{topic.title}</Text>
            <Image testID="help-image-0" source={source} style={{ width: 32, height: 32 }} />
            <Text testID="help-host">{bodyLine(module)}</Text>
        </View>
    )
}

function NavLink({ name, label, href }: { name: string; label: string; href: string }) {
    return (
        <Link testID={`nav-${name}`} href={`${href}/hello`}>
            <Text>{label}</Text>
        </Link>
    )
}

export default function Packages() {
    const links = entries.map((entry) => <NavLink key={entry.package} name={entry.package} label={entry.label} href={entry.href} />)
    return (
        <View style={{ flex: 1, alignItems: 'center', justifyContent: 'center', gap: 12 }}>
            {links}
            <Suspense fallback={<Text>Loading help</Text>}>
                <FirstTopic />
            </Suspense>
        </View>
    )
}
