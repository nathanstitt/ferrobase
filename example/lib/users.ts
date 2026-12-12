// The users that `e2e/start-server.sh` makes with `ferrobase auth create-user` before `serve`, with fixed ids and
// passwords, so that a person or a browser test can sign in as each (with the email or the password below). A user id
// is a ULID. Each id here is the test id of the lower-case name (`testId` in client/tests/helpers.ts, `test_id` in
// Rust): `0`, then the bytes of the name as upper-case hex, then `0`s to 26 characters. Carol is an admin. The passwords
// are for local tests only.
export const USERS = [
    { name: 'Alice', id: '0616C696365000000000000000', email: 'alice@example.test', role: 'member', password: 'alice example password 1' },
    { name: 'Bob', id: '0626F620000000000000000000', email: 'bob@example.test', role: 'member', password: 'bob example password 22' },
    { name: 'Carol', id: '06361726F6C000000000000000', email: 'carol@example.test', role: 'admin', password: 'carol example password 333' },
] as const
