// The memory of a server of the stand-in app (`generate.mjs`): builds the app with one and with two packages, serves
// each build, and prints a Markdown table of the loaded size of a runtime (the log event `runtime_memory_loaded`) and
// of the resident memory of the process after the ready line and after a fixed workload on loopback. Fails on an error,
// never on a number.
//
//     node measure.mjs <ferrobase binary>
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import { availableParallelism, tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'

const [binary] = process.argv.slice(2).map((path) => resolve(path))
if (!binary) {
    console.error('usage: node measure.mjs <ferrobase binary>')
    process.exit(2)
}
const generator = join(dirname(fileURLToPath(import.meta.url)), 'generate.mjs')
// The writes and reads of each collection of the package `core`, the same for each app.
const CALLS = 25
const COLLECTIONS = ['items', 'tags', 'folders', 'activity']
// The resident size differs by some MiB from one start to the next: the table has the median of these starts (odd).
const RUNS = 5

// KiB. `ps` is for a run on macOS; the CI job reads /proc.
function residentKib(pid) {
    if (process.platform !== 'linux') return Number(execFileSync('ps', ['-o', 'rss=', '-p', String(pid)]).toString().trim())
    const found = /^VmRSS:\s+(\d+) kB$/m.exec(readFileSync(`/proc/${pid}/status`, 'utf8'))
    if (!found) throw new Error('no VmRSS line')
    return Number(found[1])
}

async function call(url, options) {
    const answer = await fetch(url, options)
    const text = await answer.text()
    if (!answer.ok) throw new Error(`${url}: ${answer.status} ${text}`)
}

async function workload(url) {
    for (let i = 0; i < CALLS; i++) {
        for (const collection of COLLECTIONS) {
            const route = `${url}/api/core/${collection}`
            await call(route, {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ title: `row ${i}` }),
            })
            await call(route)
        }
    }
}

// Writes and builds the app with `packages` packages.
function prepare(work, packages) {
    const app = join(work, `app-${packages}`)
    const out = join(work, `out-${packages}`)
    execFileSync(process.execPath, [generator, app, '--packages', String(packages)])
    const quiet = { stdio: ['ignore', 'ignore', 'inherit'] }
    for (const name of readdirSync(join(app, 'packages'))) {
        execFileSync(binary, ['migrate', 'generate', '--app', app, '--package', name, '--name', 'init'], quiet)
    }
    // Without the type files, the build warns for each package.
    execFileSync(binary, ['types', '--app', app], quiet)
    execFileSync(binary, ['build', '--app', app, '--out', out], quiet)
    return { app, out }
}

// One start of a server of the build, on a new data directory.
async function measure({ app, out }, data) {
    const args = ['serve', '--app', app, '--prebuilt', out, '--data', data, '--port', '0']
    const server = spawn(binary, [...args, '--public-url', 'http://localhost', '--log-format', 'json'])
    const exited = once(server, 'exit')
    let log = ''
    server.stderr.on('data', (chunk) => {
        log += chunk
    })
    try {
        const lines = createInterface({ input: server.stdout })
        // The first line, or nothing when the process ends first.
        const [line] = await Promise.race([once(lines, 'line'), once(lines, 'close')])
        const ready = line === undefined ? undefined : JSON.parse(line)
        if (ready?.event !== 'ready') throw new Error(`no ready line: ${line}`)
        const atReady = residentKib(server.pid)
        await workload(ready.url)
        const atEnd = residentKib(server.pid)
        const loaded = log
            .split('\n')
            .filter((entry) => entry.includes('runtime_memory_loaded'))
            .map((entry) => JSON.parse(entry))
            .map((event) => Number(event.fields?.bytes ?? event.bytes))
        if (loaded.length === 0 || loaded.some(Number.isNaN)) throw new Error('no size in runtime_memory_loaded')
        return { loaded: Math.max(...loaded) / 1024, atReady, atEnd }
    } catch (error) {
        process.stderr.write(log)
        throw error
    } finally {
        server.kill('SIGTERM')
        await exited
    }
}

const work = mkdtempSync(join(tmpdir(), 'memory-standin-'))
try {
    const kib = (value) => `${Math.round(value).toLocaleString('en-US')} KiB`
    console.log('### Memory of the stand-in app (fixture numbers, not TinyCld numbers)')
    console.log(`\n${process.platform} ${process.arch}, ${availableParallelism()} CPUs, median of ${RUNS} starts\n`)
    console.log('| App | Loaded size of a runtime | Resident after ready | Resident after the workload |')
    console.log('|---|---|---|---|')
    for (const [packages, name] of [
        [1, 'core alone'],
        [2, 'core with one package'],
    ]) {
        const built = prepare(work, packages)
        const runs = []
        for (let run = 0; run < RUNS; run++) {
            runs.push(await measure(built, join(work, `data-${packages}-${run}`)))
        }
        const median = (key) => runs.map((run) => run[key]).sort((a, b) => a - b)[(RUNS - 1) / 2]
        const found = { loaded: median('loaded'), atReady: median('atReady'), atEnd: median('atEnd') }
        console.log(`| ${name} | ${kib(found.loaded)} | ${kib(found.atReady)} | ${kib(found.atEnd)} |`)
    }
} finally {
    rmSync(work, { recursive: true, force: true })
}
