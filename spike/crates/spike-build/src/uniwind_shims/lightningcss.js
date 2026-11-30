// `lightningcss` for QuickJS: Rust parses the CSS with the lightningcss crate and gives the AST as JSON.
// uniwind's native processor uses only the StyleSheet visitor, which gets the whole AST in one call.
export const transform = (options) => {
    const code = String(options.code)
    const visitor = options.visitor ?? {}
    const unsupported = Object.keys(visitor).filter((key) => key !== 'StyleSheet')
    if (unsupported.length > 0 || options.analyzeDependencies) {
        throw new Error(`lightningcss shim: only the StyleSheet visitor is supported (got ${unsupported.join(', ')})`)
    }
    if (visitor.StyleSheet) visitor.StyleSheet(JSON.parse(__parseCss(code)))
    return { code }
}
export default { transform }
