// The catch body reassigns its parameter and reads it later: the derived value is inside the memo block, which is
// tested on the sentinel only.
export function C({ run }) {
    try {
        run()
    } catch (e) {
        e = String(e) + '!'
        const shown = e.toUpperCase()
        return <p>{shown}</p>
    }
    return null
}
