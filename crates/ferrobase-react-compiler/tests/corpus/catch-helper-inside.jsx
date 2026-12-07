// A function declared inside the component (not a component or a hook): the compiler compiles it as a part of the
// component.
export function Panel({ load }) {
    function attempt() {
        try {
            return load()
        } catch (failure) {
            return String(failure)
        }
    }
    return <p>{attempt()}</p>
}
