// A catch in an IIFE: the compiler inlines it into the component.
export function A({ text }) {
    const view = (() => {
        try {
            return JSON.parse(text).a
        } catch (e) {
            const m = <b>{e.message}</b>
            return m
        }
    })()
    return <div>{view}</div>
}
