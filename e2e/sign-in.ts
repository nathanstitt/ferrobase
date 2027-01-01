import { execFileSync } from 'node:child_process'
import { join } from 'node:path'
import { expect, type Page } from '@playwright/test'
import { USERS } from '../example/lib/users.ts'
import { testHome } from './test-home'

/** The lower-case name of a user of the example: `alice`, `bob` or `carol`. */
export type UserName = Lowercase<(typeof USERS)[number]['name']>

/** The user of the example named `name` (example/lib/users.ts): the id, the email and the password. */
export function userNamed(name: UserName): (typeof USERS)[number] {
    const user = USERS.find((candidate) => candidate.name.toLowerCase() === name)
    if (user === undefined) throw new Error(`no user of the example is named ${name}`)
    return user
}

/**
 * Opens the example at `base` (left out: the `baseURL` of the config) in `page`, signs in as `name` with the sign-in
 * form, and resolves when the form is gone (the notes page shows). The browser keeps the session in its refresh
 * cookie, so a later page of the same context opens signed in.
 */
export async function signIn(page: Page, name: UserName, base = ''): Promise<void> {
    await page.goto(`${base}/`)
    await signInOnForm(page, name)
}

/** Signs in as `name` with the sign-in form that `page` shows, and resolves when the form is gone. */
export async function signInOnForm(page: Page, name: UserName): Promise<void> {
    await submitSignInForm(page, name)
    await expect(page.getByTestId('sign-in')).toHaveCount(0)
}

/** Fills the sign-in form that `page` shows with the email and the password of `name`, and submits it. */
export async function submitSignInForm(page: Page, name: UserName): Promise<void> {
    const user = userNamed(name)
    await page.getByTestId('sign-in-name').fill(user.email)
    await page.getByTestId('sign-in-password').fill(user.password)
    await page.getByTestId('sign-in-submit').click()
}

/**
 * An access token of the user `name` from `ferrobase auth token` (through the control socket of the server that runs on
 * `data`), for a socket that a spec opens itself.
 */
export function tokenFor(binary: string, data: string, name: UserName): string {
    const answer = JSON.parse(execFileSync(binary, ['auth', 'token', '--user', userNamed(name).id, '--data', data, '--json'], { encoding: 'utf8', env: { ...process.env, ...testHome() } })) as {
        ok: boolean
        result?: { accessToken?: string }
    }
    const token = answer.result?.accessToken
    if (!answer.ok || token === undefined) throw new Error(`ferrobase auth token gave no token: ${JSON.stringify(answer)}`)
    return token
}

/**
 * Makes the users `names` of the example in the data directory `data` with `ferrobase auth create-user` (the direct
 * path: no server runs yet), as e2e/start-server.sh does. For a spec that starts its own server.
 */
export function createUsers(binary: string, data: string, env: NodeJS.ProcessEnv, names: readonly UserName[]): void {
    const app = join(import.meta.dirname, '..', 'example')
    for (const name of names) {
        const user = userNamed(name)
        const args = ['auth', 'create-user', '--data', data, '--app', app, '--public-url', 'http://localhost', '--id', user.id, '--email', user.email]
        execFileSync(binary, [...args, '--role', user.role, '--name', user.name, '--password-stdin'], { env, input: `${user.password}\n`, stdio: ['pipe', 'pipe', 'pipe'] })
    }
}
