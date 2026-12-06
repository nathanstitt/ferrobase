import { fromA } from './cycle-a'

export const b = (n: number) => `b${n}${fromA}`
