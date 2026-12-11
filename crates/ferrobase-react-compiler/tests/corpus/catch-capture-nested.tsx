// The try is in a nested function. The compiler compiles it as a part of the component, so the component is the
// function that is not compiled.
export function Panel({ load }: { load: () => void }) {
    function attempt() {
        try {
            load()
        } catch (failure) {
            return () => String(failure)
        }
        return () => 'ok'
    }
    return <p>{attempt()()}</p>
}
