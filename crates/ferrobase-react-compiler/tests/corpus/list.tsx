export function List({ items }: { items: { id: string; label: string }[] }) {
    const visible = items.filter((item) => item.label !== '')
    return <ul>{visible.map((item) => <li key={item.id}>{item.label}</li>)}</ul>
}
