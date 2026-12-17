// `mail` of server code (plan 1e-3, Task 8; ruling 17). This text is part of the module `ferrobase:server` (see `web.rs`).
//
// `mail.send` is one side request `{ op: 'mail.send', h, to, replyTo, subject, text, html, template, data }` that
// `sideRequest` builds: the object has no prototype and every field is a primitive (`data` is JSON text), so that no
// `toJSON` of the app can rewrite it. Each option is an own data property: a getter or an inherited value is never
// read. This half checks the types and the one-of rule; Rust checks them again, with the sizes.

/** The text option `key` of `options`: a well-formed string, or null when it is absent. */
function mailTextOption(options, key) {
    const value = ownOption('mail.send', options, key)
    if (value === undefined) return null
    if (typeof value !== 'string' || StringToWellFormed(value) !== value) throw typeError('mail.send', `${key} must be a string`)
    return value
}

const MAIL_OPTIONS = ['to', 'replyTo', 'subject', 'text', 'html', 'template', 'data']

function isMailOption(key) {
    for (let i = 0; i < MAIL_OPTIONS.length; i++) {
        if (MAIL_OPTIONS[i] === key) return true
    }
    return false
}

function invalidMailData(why) {
    return new FerrobaseError('invalid_request', `data ${why}`)
}

/**
 * The copy of one value of `data`, in objects and arrays with no prototype. It reads own data properties only: a getter,
 * an array hole, a function, a symbol, a `bigint`, a `Date`, a value that is not finite, a text that is not well formed and
 * a value nested deeper than `MAX_VALUE_DEPTH` (also a cycle) are `invalid_request`. No code of the app runs.
 */
function mailData(value, depth) {
    if (value === null || typeof value === 'boolean') return value
    if (typeof value === 'string') {
        if (StringToWellFormed(value) !== value) throw invalidMailData('has a text that is not well-formed')
        return value
    }
    if (typeof value === 'number') {
        if (!NumberIsFinite(value)) throw invalidMailData('has a number that is not finite')
        return value
    }
    const isArray = typeof value === 'object' && ArrayIsArray(value)
    if (!isArray && !isPlainObject(value)) throw invalidMailData('holds only JSON values: texts, numbers, booleans, null, arrays and plain objects')
    if (depth > MAX_VALUE_DEPTH) throw invalidMailData(`is nested deeper than ${MAX_VALUE_DEPTH} levels, or has a cycle`)
    if (isArray) {
        const list = nullList()
        const length = value.length
        for (let i = 0; i < length; i++) {
            const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
            if (descriptor === undefined || ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) {
                throw invalidMailData('has an array with a hole or a getter')
            }
            append(list, mailData(descriptor.value, depth + 1))
        }
        return list
    }
    const object = { __proto__: null }
    const keys = ReflectOwnKeys(value)
    for (let i = 0; i < keys.length; i++) {
        if (typeof keys[i] !== 'string') continue
        const descriptor = ReflectGetOwnPropertyDescriptor(value, keys[i])
        if (descriptor === undefined || !descriptor.enumerable) continue
        if (ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) throw invalidMailData('has a getter or a setter')
        defineValue(object, keys[i], mailData(descriptor.value, depth + 1))
    }
    return object
}

/** The checked fields of the request, as primitives. */
function mailFields(options) {
    if (!isPlainObject(options)) throw typeError('mail.send', 'the options must be an object')
    const own = ReflectOwnKeys(options)
    for (let i = 0; i < own.length; i++) {
        if (typeof own[i] === 'string' && !isMailOption(own[i])) {
            throw new FerrobaseError('invalid_request', `${StringSlice(own[i], 0, 64)} is not an option of mail.send`)
        }
    }
    const to = mailTextOption(options, 'to')
    const replyTo = mailTextOption(options, 'replyTo')
    const subject = mailTextOption(options, 'subject')
    const text = mailTextOption(options, 'text')
    const html = mailTextOption(options, 'html')
    const template = mailTextOption(options, 'template')
    const data = ownOption('mail.send', options, 'data')
    if (to === null) throw typeError('mail.send', 'to is required')
    if (template !== null) {
        if (subject !== null || text !== null || html !== null) throw typeError('mail.send', 'a template takes no subject, text or html')
    } else {
        if (subject === null || text === null) throw typeError('mail.send', 'give a template, or a subject and a text')
        if (data !== undefined) throw typeError('mail.send', 'data goes with a template')
    }
    if (data !== undefined && !isPlainObject(data)) throw typeError('mail.send', 'data must be a plain object')
    const sent = data === undefined ? null : JSONStringify(mailData(data, 0))
    return { to, replyTo, subject, text, html, template, data: sent }
}

function mailSend(P, options) {
    // Not an async function: at the load, in a hook and in a transaction `mail.send` throws at once, as `fetch` does.
    checkNotInSeed('mail.send')
    checkTimers('mail.send')
    return sendMail(P, options)
}

async function sendMail(P, options) {
    const fields = mailFields(options)
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    const answer = await askIn(P, sideRequest('mail.send', newSideHandle(), fields))
    return { transport: answer.transport, code: answer.code }
}
