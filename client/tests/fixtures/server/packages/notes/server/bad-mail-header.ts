// An `autoSubmitted` that is not one of the four values.
import { mail } from 'ferrobase:server'

export async function run(): Promise<void> {
    await mail.send({ to: 'a@b.example', subject: 's', text: 't', autoSubmitted: 'yes' }) // error here
}
