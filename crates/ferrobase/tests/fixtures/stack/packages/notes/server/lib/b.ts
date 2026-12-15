const twice = (n: number): number => { const doubled: number = n * 2; return doubled }
const EXTRA: number = twice(2)
interface Sized { size: number }
const fail = (input: Sized): never => { throw new Error(`too deep at ${input.size}`) }

/** The second step: it calls `fail`, which throws on line 4. */
export function second(size: number): number {
    return fail({ size: size + EXTRA })
}
