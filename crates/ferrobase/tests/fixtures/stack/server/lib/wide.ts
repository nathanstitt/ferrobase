// QuickJS gives the column of a frame in bytes of UTF-8; the source map counts UTF-16 units. On the throw lines below,
// text before the call of `made` differs in the two counts (wide) or not (narrow). The tests read the lines of this file.
const made = (): Error => new Error('wide')
const pick = (_label: string, error: Error, ..._rest: number[]): Error => error
const a: number = 1, b: number = 2, c: number = 3, d: number = 4
export function wide(): never { throw pick('😀😀😀😀😀😀😀😀ééé€€€', made(), a, b, c, d) }
export function narrow(): never { throw pick('xxxxxxxx', made(), a, b, c, d) }
