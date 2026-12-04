// The users of the example, with fixed ids, so that a command line can create them with `--dev-user <id>`. A user id is a
// ULID. Each id here is the test id of the lower-case name (`testId` in client/tests/helpers.ts, `test_id` in Rust): `0`,
// then the bytes of the name as upper-case hex, then `0`s to 26 characters.
export const USERS = [
    { name: 'Alice', id: '0616C696365000000000000000' },
    { name: 'Bob', id: '0626F620000000000000000000' },
    { name: 'Carol', id: '06361726F6C000000000000000' },
] as const

/** The id of the user that `?user=` names: the lower-case name of a user above (`alice`), or else the text as the id. */
export function userIdOf(param: string): string {
    const known = USERS.find((user) => user.name.toLowerCase() === param)
    return known?.id ?? param
}
