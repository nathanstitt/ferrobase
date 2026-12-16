import { second } from './b'
export function first(title: string): number {
    const size: number = second(title.length)
    return size + 1
}
