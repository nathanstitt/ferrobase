import { a } from './cycle-a'
import data from './data.json'

export const lazyResult = `${data.name}:${a()}`
