// A ttl that is not a number.
import { kv } from 'ferrobase:server'

export async function run(): Promise<void> {
    await kv.set('k', 1, { ttl: '5' }) // error here
}
