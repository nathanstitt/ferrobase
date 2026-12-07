// A module-level binding with the name of the catch parameter: an output that drops the parameter's declaration
// would resolve `e` to this binding, not to an undeclared name. The guard of the tests checks the binding that each
// reference resolves to.
import { useState } from 'react'

const e = 5

export function useShadow(send) {
    const [, setKept] = useState()
    const run = () => {
        try {
            send()
        } catch (e) {
            e = 1
            setKept(() => () => e)
        }
        return () => e
    }
    return run
}
