// The parameter is reassigned and passed to a call; the element does not read it. Right in both compilers; the
// crate declines the function all the same (the rule's cost).
export function C({ run, report }) {
    try {
        run()
    } catch (e) {
        e = String(e) + '!'
        report(e)
        return <p>x</p>
    }
    return null
}
