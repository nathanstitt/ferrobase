export function Badge({ level }: { level: number }) {
    enum Size {
        Small,
        Large,
    }
    const size = level > 1 ? Size.Large : Size.Small
    return <span>{size}</span>
}

export function Plain({ text }: { text: string }) {
    return <i>{text}</i>
}
