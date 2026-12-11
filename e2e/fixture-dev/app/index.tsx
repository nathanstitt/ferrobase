import { Link } from 'one'
import { Counter } from './Counter'

export default function Home() {
    return (
        <div>
            <h1 className="title" data-testid="title">
                Home
            </h1>
            <Counter />
            <Link href="/about">About</Link>
        </div>
    )
}
