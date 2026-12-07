// The way out: the try/catch is in a function declared at module level. It is not a component or a hook, and not
// inside one, so the component is compiled and the call is tested on its argument.
function parse(text) {
    try {
        return { ok: true, value: JSON.parse(text) }
    } catch (e) {
        return { ok: false, error: e.message }
    }
}

export function A({ text }) {
    const parsed = parse(text)
    return <p>{parsed.ok ? 'ok' : parsed.error}</p>
}
