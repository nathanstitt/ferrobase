import { useReducer } from 'react'
function reduce(state: number, action: 'up' | 'down') {
    return action === 'up' ? state + 1 : state - 1
}
export function Stepper() {
    const [value, dispatch] = useReducer(reduce, 0)
    return <div><button onClick={() => dispatch('down')}>-</button>{value}<button onClick={() => dispatch('up')}>+</button></div>
}
