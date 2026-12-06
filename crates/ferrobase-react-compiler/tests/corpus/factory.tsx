export function makeLabel(prefix: string) {
    function Label({ text }: { text: string }) {
        return <span>{prefix}{text}</span>
    }
    return Label
}
