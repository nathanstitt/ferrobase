// `files` of server code (plan 1e-2, Task 12; ruling 25). This text is part of the module `ferrobase:server` (see `web.rs`).
//
// Each call is one side request `{ op: 'files.<name>', h, ...fields }` that `sideRequest` builds: the object has no
// prototype and every field is a primitive, so that no `toJSON` of the app can rewrite it and no value of the app reaches
// a path, a query or a signature unchecked. Rust checks each field again. A body goes as `fetch` sends one: the bytes
// with the request, or a stream of the call that the JS writes (`body.outgoing`).

const MAX_FILE_URL_MINUTES = 7 * 24 * 60
// A claimed type is at most 255 bytes; Rust checks the bytes and the form (`type/subtype`).
const MAX_FILE_TYPE_LENGTH = 255

/** The id of a file: a text. Rust checks that it is a ULID. */
function fileId(name, id) {
    if (typeof id !== 'string') throw typeError(name, 'the id must be a string')
    return id
}

/** The options object of a call, or `undefined`. */
function fileOptions(name, options) {
    if (options !== undefined && (options === null || typeof options !== 'object')) throw typeError(name, 'the options must be an object')
    return options
}

/** The own data property `key` of `options` as a text, or null for none. */
function fileTextOption(name, options, key) {
    const value = options === undefined ? undefined : ownOption(name, options, key)
    if (value === undefined) return null
    if (typeof value !== 'string' || StringToWellFormed(value) !== value) throw typeError(name, `${key} must be a text`)
    if (key === 'type' && value.length > MAX_FILE_TYPE_LENGTH) throw typeError(name, `type is at most ${MAX_FILE_TYPE_LENGTH} characters`)
    return value
}

/** The answer of a side request of `files`: an error is thrown as its `FerrobaseError`. */
function filesAnswer(answer) {
    if (answer.error !== undefined) throw new FerrobaseError(answer.error.code, answer.error.message)
    return answer
}

/** One side request of `files` with primitive fields; the answer object. */
async function filesCall(P, op, fields) {
    return filesAnswer(await askIn(P, sideRequest(op, newSideHandle(), fields)))
}

function filesPut(P, body, options) {
    // Not an async function: at the load, in a hook and in a transaction `files.put` throws at once, as `fetch` does.
    checkTimers('files.put')
    return putFile(P, body, options)
}

async function putFile(P, body, options) {
    const name = fileTextOption('files.put', fileOptions('files.put', options), 'name')
    const type = fileTextOption('files.put', options, 'type')
    const { record } = extractBody(body)
    let sent = 'none'
    let bytes
    if (record.stream !== null) {
        sent = (await ask(sideRequest('body.outgoing', newSideHandle()))).stream
        // The pipe cuts the stream when its source fails, and Rust then ends the upload with `upload_cut`.
        markHandled(pipeToOutgoing(streamState(record.stream, 'files.put'), sent))
    } else if (record.bytes !== null) {
        sent = 'bytes'
        bytes = record.bytes
    }
    const message = sideRequest('files.put', newSideHandle(), { name, type, body: sent })
    const pair = await P.requestBytes(JSONStringify(message), bytes)
    return filesAnswer(JSONParse(pair[0])).file
}

/** Whether `text` is the form of a thumbnail size: 1 to 4 digits, `x`, 1 to 4 digits. */
function isThumbSize(text) {
    let x = -1
    for (let i = 0; i < text.length && i < 10; i++) {
        const c = text[i]
        if (c === 'x' && x === -1) x = i
        else if (!(c >= '0' && c <= '9')) return false
    }
    return text.length <= 9 && x >= 1 && x <= 4 && text.length - x >= 2 && text.length - x <= 5
}

function filesGet(P, id, options) {
    checkTimers('files.get')
    return getFile(P, id, options)
}

async function getFile(P, id, options) {
    fileId('files.get', id)
    const thumb = fileTextOption('files.get', fileOptions('files.get', options), 'thumb')
    if (thumb !== null && !isThumbSize(thumb)) throw typeError('files.get', "thumb must be a size such as '200x200'")
    const answer = await filesCall(P, 'files.get', { id, thumb })
    return { file: answer.file, body: incomingStream(answer.stream) }
}

function filesUrl(P, id, options) {
    checkTimers('files.url')
    return fileUrl(P, id, options)
}

async function fileUrl(P, id, options) {
    fileId('files.url', id)
    fileOptions('files.url', options)
    const minutes = options === undefined ? undefined : ownOption('files.url', options, 'minutes')
    if (minutes !== undefined && (!NumberIsInteger(minutes) || minutes < 1 || minutes > MAX_FILE_URL_MINUTES)) {
        throw typeError('files.url', `minutes must be an integer from 1 to ${MAX_FILE_URL_MINUTES} (7 days)`)
    }
    return (await filesCall(P, 'files.url', { id, minutes: minutes === undefined ? null : minutes })).url
}

function filesDelete(P, id) {
    checkTimers('files.delete')
    return deleteFile(P, id)
}

async function deleteFile(P, id) {
    await filesCall(P, 'files.delete', { id: fileId('files.delete', id) })
    return true
}
