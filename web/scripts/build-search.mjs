import { createIndex, close } from 'pagefind'

const { index, errors: createErrors } = await createIndex({
    rootSelector: '.docs-article',
})

if (createErrors && createErrors.length > 0) {
    console.error('pagefind createIndex errors:', createErrors)
    process.exit(1)
}

if (!index) {
    console.error('pagefind createIndex returned no index')
    process.exit(1)
}

const { errors: addErrors } = await index.addDirectory({ path: 'dist' })
if (addErrors && addErrors.length > 0) {
    console.error('pagefind addDirectory errors:', addErrors)
    process.exit(1)
}

const { errors: writeErrors } = await index.writeFiles({ outputPath: 'dist/pagefind' })
if (writeErrors && writeErrors.length > 0) {
    console.error('pagefind writeFiles errors:', writeErrors)
    process.exit(1)
}

await close()
console.log('pagefind index written to dist/pagefind')
