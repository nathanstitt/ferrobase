export function Squares({ n }: { n: number }) {
    const squares: number[] = []
    for (let i = 0; i < n; i++) {
        squares.push(i * i)
    }
    let total = 0
    let k = 0
    while (k < squares.length) {
        total += squares[k]
        k++
    }
    return <p>{squares.join(',')} = {total}</p>
}
