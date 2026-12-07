// A component that reads the implicit `arguments` object. The plugin compiles it and memoises `Array.from(arguments)`
// on the sentinel only, so a later render with other arguments shows the first ones; the port does not compile it.
export function List() {
    const items = Array.from(arguments)
    return <p>{items.join(',')}</p>
}
