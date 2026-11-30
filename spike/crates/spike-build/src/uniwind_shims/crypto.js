// `crypto` for QuickJS: only what uniwind's artifact writer imports; the probe does not call it.
export const randomBytes = () => ({ toString: () => '000000000000' })
export const createHash = () => {
    throw new Error('createHash is not supported in the probe')
}
export default { randomBytes, createHash }
