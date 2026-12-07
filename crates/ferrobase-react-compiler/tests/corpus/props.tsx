export function Props({ title, count }: { title: string; count: number }) {
    return <section><h1>{title}</h1><p>{count * 2}</p></section>
}
