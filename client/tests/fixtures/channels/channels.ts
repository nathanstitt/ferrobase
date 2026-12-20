// The channel of the channel tests (tests/channel.test.ts) on the real server. tests/global-setup.ts copies this file to
// `packages/notes/server/channels.ts` of the app copy and imports it from the server code of the package.
import { channels } from 'ferrobase:server'

channels.define('notes.feed', { subscribe: 'signedIn', publish: 'signedIn' })
