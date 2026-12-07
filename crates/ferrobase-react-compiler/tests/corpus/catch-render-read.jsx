// The catch body renders its parameter, with no reassignment. Both compilers memoise the element on the sentinel only.
export function C({ run }) {
    try {
        run()
    } catch (e) {
        return <p>{String(e)}</p>
    }
    return null
}
