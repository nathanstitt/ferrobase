// A process that holds a SQL queue storage open on a directory, with one entry, until its standard input ends
// (queue-sqlite.test.ts: a second process on the same directory). It prints `ready` when the store is open. A test tool.

import { sqlQueue } from '../src/sqlite-queue.ts'
import { nodeSqliteDriver } from './node-sqlite-driver.ts'

const directory = process.argv[2]
if (directory === undefined) throw new Error('give the directory of the queue files')
const store = await sqlQueue(nodeSqliteDriver(directory)).open({ server: 'https://sqlite.test', user: 'alice' }, 'other')
await store.add({ key: 'held', ops: '[]', mutations: '[]', createdAt: 1, sentUnder: null, bytes: 2 })
process.stdout.write('ready\n')
process.stdin.on('end', () => process.exit(0))
process.stdin.resume()
