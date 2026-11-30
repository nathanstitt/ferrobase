import fs from 'node:fs'
import { compile } from 'tailwindcss'
const pkg = process.argv[2]
const compiler = await compile(fs.readFileSync('/tmp/tw-in.css', 'utf8'), {
    base: '/tmp',
    loadStylesheet: async (id, base) => {
        const path = id === 'tailwindcss' ? `${pkg}/index.css` : `${base}/${id}`
        return { path, base: path.slice(0, path.lastIndexOf('/')), content: fs.readFileSync(path, 'utf8') }
    },
})
fs.writeFileSync('/tmp/tw-node.css', compiler.build(process.argv[3].split(',')))
