import { b } from './cycle-b'

export const a = () => `a${b(1)}`
export const fromA = 'A'
