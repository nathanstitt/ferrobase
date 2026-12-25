// A recipient that is a number, and a limit read as a text: each limit is a number.
import { mail } from 'ferrobase:server'

export async function run(): Promise<void> {
    await mail.send({ to: 5, subject: 's', text: 't' }) // error here
    const n: string = (await mail.limits()).maxRecipients // error here
    void n
}
