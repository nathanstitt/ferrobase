import '../global.css'
import { Slot } from 'one'
import { logStart } from '../lib/app-log'

logStart()

export default function Layout() {
    return <Slot />
}
