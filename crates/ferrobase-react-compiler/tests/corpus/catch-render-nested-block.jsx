// The parameter is reassigned in a nested block and rendered through a call outside the memo block. Both compilers
// test the value in the memo block, so this output is right; the crate declines the function all the same (the
// rule's cost).
export function C({ run, loud }) {
    try {
        run()
    } catch (e) {
        if (loud) {
            e = String(e) + '!'
        }
        return <p>{String(e)}</p>
    }
    return null
}
