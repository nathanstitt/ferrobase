// A destructured catch parameter that the catch body reassigns and renders.
export function C({ run }) {
    try {
        run()
    } catch ({ message }) {
        message = message + '!'
        return <p>{message}</p>
    }
    return null
}
