import '../global.css'
import { Slot } from 'one'
import { logStart } from '../lib/spike-updates'

// Spike 2: one log line at each start of a JS context, with the running bundle's label and update id.
logStart()

export default function Layout() {
    return <Slot />
}
