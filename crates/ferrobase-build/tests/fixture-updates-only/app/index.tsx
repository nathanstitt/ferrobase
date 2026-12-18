// The one route of the fixture: it imports `@ferrobase/client/updates` and nothing else of the client.
import { opensScreens, parseConnectLink, updateState } from '@ferrobase/client/updates'

export default function Home() {
    const request = parseConnectLink('fixture:///?server=https://example.test')
    return `${opensScreens(updateState())} ${request?.server ?? ''}`
}
