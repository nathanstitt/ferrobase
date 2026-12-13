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

/** The checked fields of the request, as primitives. */
function mailFields(options) {
    if (!isPlainObject(options)) throw typeError('mail.send', 'the options must be an object')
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
    const sent = data === undefined ? null : JSONStringify(safeCopy(data, 0, 'data'))
    return { to, replyTo, subject, text, html, template, data: sent }
}

function mailSend(options) {
    // Not an async function: at the load, in a hook and in a transaction `mail.send` throws at once, as `fetch` does.
    checkTimers('mail.send')
    return sendMail(options)
}

async function sendMail(options) {
    const fields = mailFields(options)
    // `ask` throws the `FerrobaseError` of an answer with an error.
    const answer = await ask(sideRequest('mail.send', newSideHandle(), fields))
    return { transport: answer.transport, code: answer.code }
}
