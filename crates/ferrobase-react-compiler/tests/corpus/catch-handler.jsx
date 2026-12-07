// A catch in an event handler: no memo block is in the handler. The crate does not compile the component all the
// same (the cost of its one catch rule).
export function C({ run, report }) {
    const onClick = () => {
        try {
            run()
        } catch (e) {
            report(e)
        }
    }
    return <p onClick={onClick}>x</p>
}
