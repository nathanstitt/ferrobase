// The catch body reassigns its parameter and renders it. Both compilers memoise the element on the sentinel only (a
// later error shows the first one), so the crate does not compile the function.
export function C({ run }) {
    try {
        run()
    } catch (e) {
        e = String(e) + '!'
        return <p>{e}</p>
    }
    return null
}
