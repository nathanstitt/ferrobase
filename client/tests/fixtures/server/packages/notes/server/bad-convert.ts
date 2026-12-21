// A model format that is not one of the two.
import { convert } from 'ferrobase:server'

export async function run(bytes: Uint8Array): Promise<unknown> {
    return (await convert.read(bytes, { format: 'pdf' })).model // error here
}
