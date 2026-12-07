// A catch parameter that nothing reads, a catch with no parameter, and a catch in a callback: compiled.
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

export function E({ run, report }) {
    const onClick = () => {
        try {
            run()
        } catch (e) {
            report(e)
        }
    }
    return <p onClick={onClick}>x</p>
}
