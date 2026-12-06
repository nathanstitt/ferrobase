export function Picker<T extends { id: string }>({ items, render }: { items: T[]; render: (item: T) => string }) {
    return <ul>{items.map((item) => <li key={item.id}>{render(item)}</li>)}</ul>
}
