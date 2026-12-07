export function Greeting({ name = 'guest', tags = [] }: { name?: string; tags?: string[] }) {
    const { length = 0 } = tags
    return <p>{name} {length}</p>
}
