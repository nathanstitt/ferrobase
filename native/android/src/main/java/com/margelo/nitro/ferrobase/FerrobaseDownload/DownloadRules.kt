package com.margelo.nitro.ferrobase

import java.io.IOException
import java.net.URI
import java.net.URISyntaxException
import java.nio.CharBuffer
import java.nio.channels.OverlappingFileLockException
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction

// The pure rules of FerrobaseDownload. This file has no Android or OkHttp import: the JVM build in
// native/android/rules-test compiles it with its unit tests.

// The codes of the reject messages (`<Code>: <text>`), as FilesError of @ferrobase/client/files.
enum class DownloadErrorCode {
    InvalidName,
    InvalidRequest,
    Exists,
    TooLarge,
    NoSpace,
    HttpStatus,
    TooManyRedirects,
    InsecureRedirect,
    Aborted,
    Busy,
    Network,
    Io,
    Unsupported,
}

class DownloadException(val code: DownloadErrorCode, text: String, cause: Throwable? = null) :
    Exception("${code.name}: $text", cause)

// All Kotlin code of the pod is in one package, so the types of these rules are nested in DownloadRules: a later
// module cannot clash with them.
object DownloadRules {
    data class Origin(val scheme: String, val host: String, val port: Int)

    // One request of a download: its URL, the caller headers that it sends, and the count of redirects before it.
    data class Hop<H>(val url: URI, val headers: List<H>, val redirects: Int)

    const val MAX_REDIRECTS = 10
    const val MAX_NAME_BYTES = 255
    const val MAX_ERROR_VALUE = 64
    const val PROGRESS_BYTES = 256L * 1024
    const val COPY_BLOCK_BYTES = 64 * 1024
    const val PART_TOKEN_BYTES = 16
    private const val PART_SUFFIX = ".ferrobase-part"
    private val REDIRECT_STATUSES = setOf(301, 302, 303, 307, 308)
    private const val MAX_SAFE_INTEGER = 9007199254740991.0
    private val PART_FILE = Regex("^\\..+\\.[0-9a-f]{32}\\.ferrobase-part$", RegexOption.DOT_MATCHES_ALL)

    fun originOf(uri: URI): Origin {
        val scheme = uri.scheme.lowercase()
        val port = if (uri.port != -1) uri.port else if (scheme == "https") 443 else 80
        return Origin(scheme, uri.host.lowercase(), port)
    }

    fun sameOrigin(a: URI, b: URI): Boolean = originOf(a) == originOf(b)

    // The URL that the caller gives: http or https, with a host. Other schemes (file:, content:, data:) fail.
    fun firstUrl(url: String): URI {
        val uri = try {
            URI(url)
        } catch (error: URISyntaxException) {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "the URL is not valid: ${error.reason}")
        }
        val scheme = uri.scheme?.lowercase()
        if (scheme != "http" && scheme != "https") {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "only http and https URLs are supported")
        }
        if (uri.host.isNullOrEmpty()) {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "the URL has no host")
        }
        return uri
    }

    // The next request after an answer with this status, or null when the answer is not a redirect. A redirect to a
    // new origin drops all caller headers, and they stay dropped for the next redirects.
    fun <H> nextHop(current: Hop<H>, status: Int, location: String?): Hop<H>? {
        if (status !in REDIRECT_STATUSES) {
            return null
        }
        if (current.redirects >= MAX_REDIRECTS) {
            throw DownloadException(DownloadErrorCode.TooManyRedirects, "more than $MAX_REDIRECTS redirects")
        }
        val raw = location?.trim()
        if (raw.isNullOrEmpty()) {
            throw DownloadException(DownloadErrorCode.Network, "the redirect ($status) has no Location")
        }
        val next = try {
            resolveBase(current.url).resolve(URI(raw))
        } catch (error: URISyntaxException) {
            throw DownloadException(DownloadErrorCode.Network, "the Location of the redirect is not valid: ${error.reason}")
        }
        val scheme = next.scheme?.lowercase()
        if (scheme != "http" && scheme != "https") {
            throw DownloadException(DownloadErrorCode.InsecureRedirect, "a redirect to a URL that is not http or https")
        }
        if (next.host.isNullOrEmpty()) {
            throw DownloadException(DownloadErrorCode.Network, "the Location of the redirect has no host")
        }
        if (current.url.scheme.lowercase() == "https" && scheme == "http") {
            throw DownloadException(DownloadErrorCode.InsecureRedirect, "a redirect from https to http")
        }
        val headers = if (sameOrigin(current.url, next)) current.headers else emptyList()
        return Hop(next, headers, current.redirects + 1)
    }

    // java.net.URI resolves `z` against `https://a.example` as `https://a.examplez`. RFC 3986 gives the path `/`.
    private fun resolveBase(url: URI): URI =
        if (url.rawPath.isNullOrEmpty()) URI("${url.scheme}://${url.rawAuthority}/") else url

    // When the caller sends no Accept-Encoding, the request sends `Accept-Encoding: identity`, so that the server
    // sends the body with no content coding. OkHttp does not decode a body when the request sets this header itself;
    // a coded body is decoded by our code (contentCodingOf), so the file holds the decoded body, as on iOS.
    fun needsIdentityEncoding(headerNames: List<String>): Boolean =
        headerNames.none { it.equals("Accept-Encoding", ignoreCase = true) }

    // The content coding of an answer. The file holds the decoded body on both platforms.
    enum class ContentCoding { Identity, Gzip, Deflate }

    // The Content-Encoding value: absent, empty or `identity`, `gzip` or `deflate` (case ignored). Each other value
    // (also a list such as `gzip, deflate`) fails, so that no platform writes bytes that the other cannot decode.
    fun contentCodingOf(header: String?): ContentCoding {
        val value = header?.trim() ?: ""
        return when (value.lowercase()) {
            "", "identity" -> ContentCoding.Identity
            "gzip" -> ContentCoding.Gzip
            "deflate" -> ContentCoding.Deflate
            else -> throw DownloadException(DownloadErrorCode.Network, "unsupported content encoding ${clip(value)}")
        }
    }

    // All Content-Encoding lines of an answer (OkHttp's response.headers(name)). They are joined with ", ", as iOS
    // does, so two lines are a list of codings and fail. response.header(name) would give only the last line.
    fun contentCodingOf(lines: List<String>): ContentCoding = contentCodingOf(lines.joinToString(", "))

    // A value from the server, cut to at most MAX_ERROR_VALUE code points for an error text.
    private fun clip(value: String): String =
        if (value.codePointCount(0, value.length) <= MAX_ERROR_VALUE) {
            value
        } else {
            value.substring(0, value.offsetByCodePoints(0, MAX_ERROR_VALUE))
        }

    // The total for the checks before the first byte and for the progress. With a content coding, Content-Length is
    // the coded size, so the total is not known (-1).
    fun expectedTotal(contentLength: Long, coding: ContentCoding): Long =
        if (coding == ContentCoding.Identity) contentLength else -1L

    // 1-255 bytes of UTF-8, not `.` or `..`, with no `/`, `\`, NUL or control character. A name that looks like a
    // part file fails too: a later start in that directory could delete it.
    fun checkFileName(name: String) {
        if (name == "." || name == "..") {
            throw DownloadException(DownloadErrorCode.InvalidName, "the file name cannot be . or ..")
        }
        if (name.any { it == '/' || it == '\\' || Character.isISOControl(it) }) {
            throw DownloadException(DownloadErrorCode.InvalidName, "the file name has a separator or a control character")
        }
        val bytes = utf8Length(name)
            ?: throw DownloadException(DownloadErrorCode.InvalidName, "the file name is not valid Unicode")
        if (bytes < 1 || bytes > MAX_NAME_BYTES) {
            throw DownloadException(DownloadErrorCode.InvalidName, "the file name is not 1-$MAX_NAME_BYTES bytes of UTF-8")
        }
        if (isPartFileName(name)) {
            throw DownloadException(DownloadErrorCode.InvalidName, "the file name has the form of a part file")
        }
    }

    // The token of a part file: 128 random bits (the caller gives them) in lower-case hex. Each start has its own, so
    // two processes or two instances never share a part file.
    fun partToken(bytes: ByteArray): String {
        require(bytes.size == PART_TOKEN_BYTES) { "a part token is $PART_TOKEN_BYTES bytes" }
        return bytes.joinToString("") { "%02x".format(it.toInt() and 0xff) }
    }

    // `.<fileName>.<token>.ferrobase-part`. When that is more than 255 bytes, the file name in it is cut at a code
    // point. The token keeps it unique.
    fun partFileName(fileName: String, token: String): String {
        val suffix = ".$token$PART_SUFFIX"
        val room = MAX_NAME_BYTES - 1 - suffix.length
        val out = StringBuilder(".")
        var used = 0
        var at = 0
        while (at < fileName.length) {
            val codePoint = fileName.codePointAt(at)
            val size = utf8Size(codePoint)
            if (used + size > room) {
                break
            }
            out.appendCodePoint(codePoint)
            used += size
            at += Character.charCount(codePoint)
        }
        return out.append(suffix).toString()
    }

    fun isPartFileName(name: String): Boolean = PART_FILE.matches(name)

    // Deletes each part file that no download holds. A running download holds an exclusive lock on its part file
    // until the rename. tryLock gives the lock, or null when another process holds it; an
    // OverlappingFileLockException means that this process holds it (another instance); an IOException means that
    // the file has gone. In each of these cases the file stays. The lock is released after the delete.
    fun <L> sweepStaleParts(
        names: Collection<String>,
        tryLock: (String) -> L?,
        delete: (String) -> Unit,
        release: (L) -> Unit
    ) {
        for (name in names.filter(::isPartFileName)) {
            val lock = try {
                tryLock(name)
            } catch (error: OverlappingFileLockException) {
                null
            } catch (error: IOException) {
                null
            } ?: continue
            try {
                delete(name)
            } finally {
                release(lock)
            }
        }
    }

    // The id from JS: a whole number from 0 to 2^53 - 1.
    fun idOf(value: Double): Long {
        if (!value.isFinite() || value < 0 || value > MAX_SAFE_INTEGER || value != Math.floor(value)) {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "the download id is not a whole number from 0 to 2^53 - 1")
        }
        return value.toLong()
    }

    // maxBytes from JS: absent (no limit) or a whole number that is not negative.
    fun maxBytesOf(value: Double?): Long? {
        if (value == null) {
            return null
        }
        if (!value.isFinite() || value < 0 || value != Math.floor(value)) {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "maxBytes is not a whole number that is 0 or more")
        }
        return value.toLong()
    }

    // Before the first byte. A length of -1 is not known.
    fun checkContentLength(length: Long, maxBytes: Long?, usableSpace: Long) {
        if (length < 0) {
            return
        }
        if (maxBytes != null && length > maxBytes) {
            throw DownloadException(DownloadErrorCode.TooLarge, "the body is $length bytes, more than maxBytes $maxBytes")
        }
        if (length > usableSpace) {
            throw DownloadException(DownloadErrorCode.NoSpace, "the body is $length bytes, and the disk has $usableSpace bytes free")
        }
    }

    // While it writes.
    fun checkReceived(received: Long, maxBytes: Long?) {
        if (maxBytes != null && received > maxBytes) {
            throw DownloadException(DownloadErrorCode.TooLarge, "the body is more than maxBytes $maxBytes")
        }
    }

    fun checkStatus(status: Int) {
        if (status !in 200..299) {
            throw DownloadException(DownloadErrorCode.HttpStatus, "$status the server did not answer 2xx")
        }
    }

    // The UTF-8 length, or null when the text has a lone surrogate.
    private fun utf8Length(text: String): Int? =
        try {
            Charsets.UTF_8.newEncoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .encode(CharBuffer.wrap(text))
                .remaining()
        } catch (error: CharacterCodingException) {
            null
        }

    private fun utf8Size(codePoint: Int): Int =
        when {
            codePoint < 0x80 -> 1
            codePoint < 0x800 -> 2
            codePoint < 0x10000 -> 3
            else -> 4
        }

    // Says when to call onProgress: at most once for each 256 KiB, or for each whole percent when the total is
    // known. The caller also calls onProgress once at the end.
    class ProgressGate(private val total: Long) {
        private var lastBytes = 0L
        private var lastPercent = 0L

        fun shouldReport(received: Long): Boolean {
            val percent = if (total > 0) received * 100 / total else 0L
            val byBytes = received - lastBytes >= PROGRESS_BYTES
            val byPercent = total > 0 && percent > lastPercent
            if (!byBytes && !byPercent) {
                return false
            }
            lastBytes = received
            lastPercent = maxOf(lastPercent, percent)
            return true
        }
    }
}
