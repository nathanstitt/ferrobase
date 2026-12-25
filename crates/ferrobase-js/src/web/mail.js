// `mail` of server code (plan 1e-3, Task 8; ruling 17). This text is part of the module `ferrobase:server` (see `web.rs`).
//
// `mail.send` is one side request `{ op: 'mail.send', h, to, cc, bcc, replyTo, fromName, subject, text, html, template,
// data, attachments, autoSubmitted, header }` that `sideRequest` builds: the object has no prototype and every field is
// a primitive (`to`, `cc` and `bcc` are the JSON text of a list of `{ address, name }`, `replyTo` of one, `data` of an
// object, `attachments` of a list of `{ name, type, length }` and `header` of `{ name, value }`; `autoSubmitted` is a
// string), so that no `toJSON` of the app can rewrite it. The bytes of the attachments go, in order, as the one buffer
// of the request (`P.requestBytes` with an array of views: Rust copies them, so the JS heap holds no second copy). Each
// option is an own data property: a getter or an inherited value is never read. This half checks the types, the one-of
// rule, the hard ceilings and the header texts; Rust checks them all again, with the sizes.

/** The text option `key` of `options`: a well-formed string, or null when it is absent. */
function mailTextOption(options, key) {
    const value = ownOption('mail.send', options, key)
    if (value === undefined) return null
    if (typeof value !== 'string' || StringToWellFormed(value) !== value) throw typeError('mail.send', `${key} must be a string`)
    return value
}

const MAIL_OPTIONS = [
    'to',
    'cc',
    'bcc',
    'replyTo',
    'fromName',
    'subject',
    'text',
    'html',
    'template',
    'data',
    'attachments',
    'autoSubmitted',
    'header',
]

// The hard ceilings of one mail, whatever the settings say (Rust has the same: `MAX_RECIPIENTS`, `MAX_ATTACHMENTS`,
// `MAX_ATTACHMENT_BYTES`).
const MAX_MAIL_RECIPIENTS = 500
const MAX_MAIL_ATTACHMENTS = 50
const MAX_MAIL_ATTACHMENT_BYTES = 26214400
const MAX_MAIL_NAME_BYTES = 128
const MAX_MAIL_FILENAME_BYTES = 255
const MAX_MAIL_CONTENT_TYPE_BYTES = 127

// The characters that no header text holds: the set of `hidden_in_header` of the Rust read and of the builder (the
// control characters and the ranges of `HIDDEN_RANGES`: each format character, U+2028, U+2029, U+034F, U+115F, U+1160,
// U+2800, U+3164, the variation selectors and the tag block). The `u` flag reads code points, so the ranges above U+FFFF
// match too.
const HIDDEN_IN_HEADER =
    /[\u0000-\u001f\u007f-\u009f\u00ad\u034f\u0600-\u0605\u061c\u06dd\u070f\u0890-\u0891\u08e2\u115f-\u1160\u180e\u200b-\u200f\u2028-\u202e\u2060-\u2064\u2066-\u206f\u2800\u3164\ufe00-\ufe0f\ufeff\ufff9-\ufffb\u{110bd}\u{110cd}\u{13430}-\u{1343f}\u{1bca0}-\u{1bca3}\u{1d173}-\u{1d17a}\u{e0000}-\u{e007f}\u{e0100}-\u{e01ef}]/u
// A name or a filename with whitespace at its start or end, or two whitespace characters in a row (final fix M4). The
// class is the White_Space set of Rust's `char::is_whitespace`.
const BADLY_SPACED = /^[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]|[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]$|[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]{2}/
const NOT_IN_A_NAME = /["<>]/
const NOT_IN_A_FILENAME = /["<>/\\]/
const RECIPIENT_KEYS = ['address', 'name']
const ATTACHMENT_KEYS = ['name', 'type', 'bytes']
const HEADER_KEYS = ['name', 'value']
const MAIL_CONTENT_TYPE = /^[A-Za-z0-9!#$%&'*+.^_`|~-]+\/[A-Za-z0-9!#$%&'*+.^_`|~-]+$/
const AUTO_SUBMITTED_VALUES = ['auto-generated', 'auto-replied', 'auto-forwarded', 'no']
// The app header (ruling R7): `X-`, then letters, digits or hyphens, at most 64 bytes; not `X-Ferrobase-*` and not a
// header that the builder writes (ruling C18, the `BUILT_HEADERS` of Rust, in lower case).
const APP_HEADER_NAME = /^[Xx]-[A-Za-z0-9-]+$/
const FERROBASE_HEADER = /^x-ferrobase-/i
const MAX_APP_HEADER_NAME_BYTES = 64
const MAX_APP_HEADER_VALUE_BYTES = 256
const BUILT_HEADERS = [
    'from',
    'to',
    'cc',
    'bcc',
    'subject',
    'date',
    'message-id',
    'reply-to',
    'mime-version',
    'content-type',
    'content-transfer-encoding',
    'content-disposition',
    'auto-submitted',
    'x-ferrobase-origin',
]

/** The length in UTF-8 of the well-formed string `text`. */
function utf8Length(text) {
    let length = 0
    for (let i = 0; i < text.length; i++) {
        const unit = StringCharCodeAt(text, i)
        if (unit < 0x80) {
            length += 1
        } else if (unit < 0x800) {
            length += 2
        } else if (unit >= 0xd800 && unit <= 0xdbff) {
            // A high surrogate of a well-formed string starts a pair: one character of 4 bytes.
            length += 4
            i++
        } else {
            length += 3
        }
    }
    return length
}

/** Refuses the header text `text` of the field `field` when it holds a hidden character. The message has no value. */
function mailHeaderText(field, text) {
    if (RegExpTest(HIDDEN_IN_HEADER, text)) throw new FerrobaseError('invalid_request', `${field} holds a line break or a hidden character`)
}

/** A text of 1 to `max` bytes of UTF-8: a string with more UTF-16 units than `max` is longer (each unit is at least a byte). */
function hasBytes(text, max) {
    return text.length > 0 && text.length <= max && utf8Length(text) <= max
}

/** Refuses a display name (a recipient name, `fromName`) that breaks the rule of a name. */
function mailName(field, name) {
    mailHeaderText(field, name)
    if (!hasBytes(name, MAX_MAIL_NAME_BYTES) || RegExpTest(NOT_IN_A_NAME, name) || RegExpTest(BADLY_SPACED, name)) {
        throw new FerrobaseError(
            'invalid_request',
            `${field} is a name of 1 to 128 bytes with no ", < or >, and no space at its start, at its end or next to a space`,
        )
    }
}

/** The value of the own data property `key` of `object`: a well-formed string, or `undefined` when it is absent. */
function mailOwnText(field, object, key) {
    const value = ownOption('mail.send', object, key)
    if (value === undefined) return undefined
    if (typeof value !== 'string' || StringToWellFormed(value) !== value) throw typeError('mail.send', `${field}.${key} must be a string`)
    return value
}

/** Refuses an own key of `object` that is not one of `keys` (whose words `names` give). */
function mailOnlyKeys(field, object, keys, names) {
    const own = ReflectOwnKeys(object)
    for (let i = 0; i < own.length; i++) {
        let known = false
        for (let k = 0; k < keys.length; k++) {
            if (own[i] === keys[k]) known = true
        }
        if (!known) throw typeError('mail.send', `${field} has a key that is not ${names}`)
    }
}

/** One recipient, `{ address, name }` with no prototype: a well-formed string, or a plain object `{ address, name? }`. */
function mailRecipient(field, value) {
    if (typeof value === 'string') {
        if (StringToWellFormed(value) !== value) throw typeError('mail.send', `${field} must be a well-formed string`)
        return { __proto__: null, address: value, name: null }
    }
    if (!isPlainObject(value)) throw typeError('mail.send', `${field} must be an address or an object { address, name }`)
    mailOnlyKeys(field, value, RECIPIENT_KEYS, 'address or name')
    const address = mailOwnText(field, value, 'address')
    if (address === undefined) throw typeError('mail.send', `${field}.address must be a string`)
    const name = mailOwnText(field, value, 'name')
    if (name !== undefined) mailName(`${field}.name`, name)
    return { __proto__: null, address, name: name === undefined ? null : name }
}

/** The number of recipients of the option `value`: 0 when it is absent, the length of an array, else 1. */
function mailRecipientCount(value) {
    if (value === undefined) return 0
    return ArrayIsArray(value) ? value.length : 1
}

/**
 * The recipients of the option `field` (one recipient or an array of them) as the JSON text of a list; null when absent.
 * `count` is the `mailRecipientCount` of `value`, read once: a `length` that changes between two reads (a `Proxy`) cannot
 * pass the cap with one value and be read with another.
 */
function mailRecipientList(field, value, count) {
    if (value === undefined) return null
    const list = nullList()
    if (!ArrayIsArray(value)) {
        append(list, mailRecipient(`${field}[0]`, value))
        return JSONStringify(list)
    }
    for (let i = 0; i < count; i++) {
        const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
        if (descriptor === undefined || ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) {
            throw typeError('mail.send', `${field} has a hole or a getter`)
        }
        append(list, mailRecipient(`${field}[${i}]`, descriptor.value))
    }
    return JSONStringify(list)
}

/** One attachment `{ name, type, bytes }`: `bytes` is a view of the caller's memory (a typed array, a `DataView`) or an `ArrayBuffer`. */
function mailAttachment(field, value) {
    if (!isPlainObject(value)) throw typeError('mail.send', `${field} must be an object { name, type, bytes }`)
    mailOnlyKeys(field, value, ATTACHMENT_KEYS, 'name, type or bytes')
    const name = mailOwnText(field, value, 'name')
    if (name === undefined) throw typeError('mail.send', `${field}.name must be a string`)
    const type = mailOwnText(field, value, 'type')
    if (type === undefined) throw typeError('mail.send', `${field}.type must be a string`)
    const bytes = asBytes(ownOption('mail.send', value, 'bytes'))
    if (bytes === undefined) throw typeError('mail.send', `${field}.bytes must be a Uint8Array, another ArrayBuffer view or an ArrayBuffer`)
    mailHeaderText(`${field}.name`, name)
    if (!hasBytes(name, MAX_MAIL_FILENAME_BYTES) || RegExpTest(NOT_IN_A_FILENAME, name) || RegExpTest(BADLY_SPACED, name)) {
        throw new FerrobaseError(
            'invalid_request',
            `${field}.name is a filename of 1 to 255 bytes with no ", <, >, / or \\, and no space at its start, at its end or next to a space`,
        )
    }
    mailHeaderText(`${field}.type`, type)
    if (type.length > MAX_MAIL_CONTENT_TYPE_BYTES || !RegExpTest(MAIL_CONTENT_TYPE, type)) {
        throw new FerrobaseError('invalid_request', `${field}.type is a content type token/token of at most 127 bytes, with no parameters`)
    }
    return { __proto__: null, name, type, bytes }
}

function attachmentsTooLarge() {
    return new FerrobaseError('attachment_too_large', `the attachments of a mail are at most ${MAX_MAIL_ATTACHMENT_BYTES} bytes in all`)
}

/**
 * The attachments: the JSON text of their list (`{ name, type, length }`) and the list of their bytes, the parts of the
 * one buffer of the request. Null when there is none. The count is checked before any attachment is read, and the sum
 * of the lengths before any part goes to Rust.
 */
function mailAttachments(value) {
    if (value === undefined) return null
    if (!ArrayIsArray(value)) throw typeError('mail.send', 'attachments must be an array')
    const count = value.length
    if (count > MAX_MAIL_ATTACHMENTS) throw new FerrobaseError('limit_exceeded', `a mail has at most ${MAX_MAIL_ATTACHMENTS} attachments`)
    if (count === 0) return null
    const declared = nullList()
    const parts = nullList()
    let total = 0
    for (let i = 0; i < count; i++) {
        const descriptor = ReflectGetOwnPropertyDescriptor(value, i)
        if (descriptor === undefined || ReflectGetOwnPropertyDescriptor(descriptor, 'value') === undefined) {
            throw typeError('mail.send', 'attachments has a hole or a getter')
        }
        const attachment = mailAttachment(`attachments[${i}]`, descriptor.value)
        const length = TypedArrayLength(attachment.bytes)
        total += length
        append(declared, { __proto__: null, name: attachment.name, type: attachment.type, length })
        append(parts, attachment.bytes)
    }
    if (total > MAX_MAIL_ATTACHMENT_BYTES) throw attachmentsTooLarge()
    return { __proto__: null, list: JSONStringify(declared), parts }
}

/** The option `autoSubmitted`: one of the four values, or null when it is absent. */
function mailAutoSubmitted(value) {
    if (value === undefined) return null
    if (typeof value !== 'string') throw typeError('mail.send', 'autoSubmitted must be a string')
    for (let i = 0; i < AUTO_SUBMITTED_VALUES.length; i++) {
        if (AUTO_SUBMITTED_VALUES[i] === value) return value
    }
    throw new FerrobaseError('invalid_request', 'autoSubmitted is auto-generated, auto-replied, auto-forwarded or no')
}

/** True when `name` is the name of a header that the builder writes (case-insensitive). */
function isBuiltHeader(name) {
    const lower = StringToLowerCase(name)
    for (let i = 0; i < BUILT_HEADERS.length; i++) {
        if (BUILT_HEADERS[i] === lower) return true
    }
    return false
}

/** The option `header`: the JSON text of `{ name, value }` with no prototype, or null when it is absent. */
function mailHeader(value) {
    if (value === undefined) return null
    if (!isPlainObject(value)) throw typeError('mail.send', 'header must be an object { name, value }')
    mailOnlyKeys('header', value, HEADER_KEYS, 'name or value')
    const name = mailOwnText('header', value, 'name')
    if (name === undefined) throw typeError('mail.send', 'header.name must be a string')
    const text = mailOwnText('header', value, 'value')
    if (text === undefined) throw typeError('mail.send', 'header.value must be a string')
    // The name is ASCII when it passes the pattern, so its UTF-16 length is its length in bytes.
    if (!RegExpTest(APP_HEADER_NAME, name) || name.length > MAX_APP_HEADER_NAME_BYTES || RegExpTest(FERROBASE_HEADER, name) || isBuiltHeader(name)) {
        throw new FerrobaseError('invalid_request', 'header.name is X- and letters, digits or hyphens, at most 64 bytes, and not a header of the server')
    }
    if (RegExpTest(HIDDEN_IN_HEADER, text) || !hasBytes(text, MAX_APP_HEADER_VALUE_BYTES)) {
        throw new FerrobaseError('invalid_request', 'header.value is 1 to 256 bytes with no line break or hidden character')
    }
    return JSONStringify({ __proto__: null, name, value: text })
}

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
    const toOption = ownOption('mail.send', options, 'to')
    const ccOption = ownOption('mail.send', options, 'cc')
    const bccOption = ownOption('mail.send', options, 'bcc')
    if (toOption === undefined) throw typeError('mail.send', 'to is required')
    // The count comes before any recipient is read.
    const toCount = mailRecipientCount(toOption)
    const ccCount = mailRecipientCount(ccOption)
    const bccCount = mailRecipientCount(bccOption)
    if (toCount + ccCount + bccCount > MAX_MAIL_RECIPIENTS) {
        throw new FerrobaseError('too_many_recipients', `a mail has at most ${MAX_MAIL_RECIPIENTS} recipients: to, cc and bcc`)
    }
    if (toCount === 0) throw new FerrobaseError('invalid_request', 'to has no recipient: a mail needs at least one')
    const to = mailRecipientList('to', toOption, toCount)
    const cc = mailRecipientList('cc', ccOption, ccCount)
    const bcc = mailRecipientList('bcc', bccOption, bccCount)
    const replyToOption = ownOption('mail.send', options, 'replyTo')
    const replyTo = replyToOption === undefined ? null : JSONStringify(mailRecipient('replyTo', replyToOption))
    const fromName = mailTextOption(options, 'fromName')
    if (fromName !== null) mailName('fromName', fromName)
    const subject = mailTextOption(options, 'subject')
    if (subject !== null) mailHeaderText('subject', subject)
    const text = mailTextOption(options, 'text')
    const html = mailTextOption(options, 'html')
    const template = mailTextOption(options, 'template')
    const data = ownOption('mail.send', options, 'data')
    if (template !== null) {
        if (subject !== null || text !== null || html !== null) throw typeError('mail.send', 'a template takes no subject, text or html')
    } else {
        if (subject === null || text === null) throw typeError('mail.send', 'give a template, or a subject and a text')
        if (data !== undefined) throw typeError('mail.send', 'data goes with a template')
    }
    if (data !== undefined && !isPlainObject(data)) throw typeError('mail.send', 'data must be a plain object')
    const sent = data === undefined ? null : JSONStringify(mailData(data, 0))
    const autoSubmitted = mailAutoSubmitted(ownOption('mail.send', options, 'autoSubmitted'))
    const header = mailHeader(ownOption('mail.send', options, 'header'))
    const attachments = mailAttachments(ownOption('mail.send', options, 'attachments'))
    const fields = {
        __proto__: null,
        to,
        cc,
        bcc,
        replyTo,
        fromName,
        subject,
        text,
        html,
        template,
        data: sent,
        attachments: attachments === null ? null : attachments.list,
        autoSubmitted,
        header,
    }
    return { __proto__: null, fields, parts: attachments === null ? undefined : attachments.parts }
}

function mailSend(P, options) {
    // Not an async function: at the load, in a hook and in a transaction `mail.send` throws at once, as `fetch` does.
    checkNotInSeed('mail.send')
    checkTimers('mail.send')
    return sendMail(P, options)
}

async function sendMail(P, options) {
    const request = mailFields(options)
    // The parts are views of the caller's memory: Rust copies them into one buffer, in order (no copy in JS).
    const pair = await P.requestBytes(JSONStringify(sideRequest('mail.send', newSideHandle(), request.fields)), request.parts)
    const answer = JSONParse(pair[0])
    if (answer.error !== undefined) throw new FerrobaseError(answer.error.code, answer.error.message)
    return { transport: answer.transport, code: answer.code, recipients: answer.recipients, refused: answer.refused }
}

// `mail.limits()` (g14, ruling C10): the side request `mail.limits`, refused in each place that refuses `mail.send`.
function mailLimits(P) {
    // Not an async function, for the same reason as `mailSend`: a refusal throws at once.
    checkNotInSeed('mail.limits')
    checkTimers('mail.limits')
    return readMailLimits(P)
}

async function readMailLimits(P) {
    // `askIn` throws the `FerrobaseError` of an answer with an error.
    const answer = await askIn(P, sideRequest('mail.limits', newSideHandle()))
    return {
        maxRecipients: answer.maxRecipients,
        maxAttachments: answer.maxAttachments,
        maxAttachmentBytes: answer.maxAttachmentBytes,
        maxMessageBytes: answer.maxMessageBytes,
        sendsPerMinute: answer.sendsPerMinute,
        packageSendsPerMinute: answer.packageSendsPerMinute,
    }
}
