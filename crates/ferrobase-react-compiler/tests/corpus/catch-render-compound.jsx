// A compound assignment of the catch parameter, then a render of it.
export function C({ run }) {
    try {
        run()
    } catch (e) {
        e += '!'
        return <p>{e}</p>
    }
    return null
}
