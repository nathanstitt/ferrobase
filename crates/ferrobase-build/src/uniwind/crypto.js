// `crypto` for QuickJS: uniwind's artifact writer names its temporary file with random bytes.
export const randomBytes = (n) => ({ toString: () => '0'.repeat(n * 2) })
export default { randomBytes }
