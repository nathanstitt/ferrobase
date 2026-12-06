// Minimal POSIX `path` for QuickJS.
const normalize = (p) => {
    const abs = p.startsWith('/')
    const out = []
    for (const s of p.split('/')) {
        if (!s || s === '.') continue
        if (s === '..') {
            if (out.length && out[out.length - 1] !== '..') out.pop()
            else if (!abs) out.push('..')
        } else out.push(s)
    }
    return (abs ? '/' : '') + out.join('/') || (abs ? '/' : '.')
}
export const sep = '/'
export const isAbsolute = (p) => p.startsWith('/')
export const join = (...parts) => normalize(parts.filter(Boolean).join('/'))
export const resolve = (...parts) => {
    let r = ''
    for (let i = parts.length - 1; i >= 0 && !r.startsWith('/'); i--) r = parts[i] + (r ? `/${r}` : '')
    if (!r.startsWith('/')) r = `${process.cwd()}/${r}`
    return normalize(r)
}
export const dirname = (p) => {
    const i = p.lastIndexOf('/')
    return i < 0 ? '.' : i === 0 ? '/' : p.slice(0, i)
}
export const basename = (p, ext) => {
    const b = p.slice(p.lastIndexOf('/') + 1)
    return ext && b.endsWith(ext) ? b.slice(0, -ext.length) : b
}
export const extname = (p) => {
    const b = basename(p)
    const i = b.lastIndexOf('.')
    return i <= 0 ? '' : b.slice(i)
}
export const relative = (from, to) => {
    const a = resolve(from).split('/').filter(Boolean)
    const b = resolve(to).split('/').filter(Boolean)
    let i = 0
    while (i < a.length && i < b.length && a[i] === b[i]) i++
    return [...a.slice(i).map(() => '..'), ...b.slice(i)].join('/')
}
export default { sep, isAbsolute, join, resolve, dirname, basename, extname, relative, normalize }
