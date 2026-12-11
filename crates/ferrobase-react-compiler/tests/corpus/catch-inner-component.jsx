// An inner component declared inside an outer one: the outer one is the compiled function, and it holds the catch.
export function Outer({ text }) {
    function Inner({ value }) {
        try {
            return <b>{JSON.parse(value).a}</b>
        } catch (e) {
            return <b>{String(e)}</b>
        }
    }
    return <div><Inner value={text} /></div>
}
