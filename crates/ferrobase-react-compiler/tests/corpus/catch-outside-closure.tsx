// A catch parameter that no nested function uses: the function is compiled.
export function Parsed({ text }: { text: string }) {
    let shown
    try {
        shown = JSON.parse(text).name
    } catch (error) {
        shown = String(error)
    }
    const onClick = () => console.log(shown)
    return <p onClick={onClick}>{shown}</p>
}
