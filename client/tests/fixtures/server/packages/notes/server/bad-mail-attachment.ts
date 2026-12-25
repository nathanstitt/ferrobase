// An attachment with no type: `type` is required.
import { mail } from 'ferrobase:server'

export async function run(): Promise<void> {
    await mail.send({ to: 'a@b.example', subject: 's', text: 't', attachments: [{ name: 'a.txt', bytes: new Uint8Array(1) }] }) // error here
}
