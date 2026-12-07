function Row({ label }: { label: string }) {
    return <li>{label}</li>
}
export function Rows({ labels }: { labels: string[] }) {
    return <ul>{labels.map((label) => <Row key={label} label={label} />)}</ul>
}
