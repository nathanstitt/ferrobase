import { inflateRawSync } from 'node:zlib'

/**
 * The text of each file of the zip archive `bytes` (a Playwright trace), by name: read through the central directory,
 * stored or deflated entries only. A trace is small: an entry of zip64 throws.
 */
export function zipTexts(bytes: Buffer): Map<string, string> {
    const end = bytes.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]))
    if (end < 0) throw new Error('not a zip archive: no end of the central directory')
    const count = bytes.readUInt16LE(end + 10)
    let at = bytes.readUInt32LE(end + 16)
    const texts = new Map<string, string>()
    for (let index = 0; index < count; index++) {
        if (bytes.readUInt32LE(at) !== 0x02014b50) throw new Error(`not a central directory header at ${at}`)
        const method = bytes.readUInt16LE(at + 10)
        const size = bytes.readUInt32LE(at + 20)
        const nameLength = bytes.readUInt16LE(at + 28)
        const extraLength = bytes.readUInt16LE(at + 30)
        const commentLength = bytes.readUInt16LE(at + 32)
        const local = bytes.readUInt32LE(at + 42)
        if (size === 0xffffffff || local === 0xffffffff) throw new Error('a zip64 entry')
        const name = bytes.toString('utf8', at + 46, at + 46 + nameLength)
        const start = local + 30 + bytes.readUInt16LE(local + 26) + bytes.readUInt16LE(local + 28)
        const data = bytes.subarray(start, start + size)
        if (method === 0) texts.set(name, data.toString('utf8'))
        else if (method === 8) texts.set(name, inflateRawSync(data).toString('utf8'))
        else throw new Error(`the zip method ${method} of ${name}`)
        at += 46 + nameLength + extraLength + commentLength
    }
    return texts
}
