// A catch parameter that nothing reads, and a catch with no parameter: compiled.
export function C({ run }) {
    try {
        run()
    } catch (e) {
        return <p>failed</p>
    }
    return null
}

export function D({ run }) {
    try {
        run()
    } catch {
        return <p>failed</p>
    }
    return null
}
