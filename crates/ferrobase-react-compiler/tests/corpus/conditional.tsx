export function Maybe({ on, label }: { on: boolean; label: string }) {
    if (!on) return null
    return <span>{label.toUpperCase()}</span>
}
