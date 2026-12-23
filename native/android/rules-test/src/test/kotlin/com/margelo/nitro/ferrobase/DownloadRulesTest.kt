package com.margelo.nitro.ferrobase

import com.margelo.nitro.ferrobase.DownloadRules.Hop
import com.margelo.nitro.ferrobase.DownloadRules.Origin
import com.margelo.nitro.ferrobase.DownloadRules.ProgressGate
import java.net.URI
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val TOKEN = "0123456789abcdef0123456789abcdef"

class DownloadRulesTest {
    private val headers = listOf("Authorization" to "Bearer x", "X-Trace" to "1")

    private fun hop(url: String, redirects: Int = 0) = Hop(URI(url), headers, redirects)

    private fun failsWith(code: DownloadErrorCode, block: () -> Unit): DownloadException {
        val error = assertFailsWith<DownloadException> { block() }
        assertEquals(code, error.code)
        assertTrue(error.message!!.startsWith("${code.name}: "), error.message)
        return error
    }

    // The origin

    @Test
    fun originIsSchemeHostAndEffectivePortInLowerCase() {
        assertEquals(Origin("https", "example.com", 443), DownloadRules.originOf(URI("HTTPS://Example.COM/a")))
        assertEquals(Origin("http", "example.com", 80), DownloadRules.originOf(URI("http://example.com")))
        assertEquals(Origin("http", "example.com", 8080), DownloadRules.originOf(URI("http://example.com:8080/")))
    }

    @Test
    fun sameOriginComparesTheEffectivePort() {
        assertTrue(DownloadRules.sameOrigin(URI("https://a.example/x"), URI("https://A.EXAMPLE:443/y?q")))
        assertTrue(DownloadRules.sameOrigin(URI("http://a.example/"), URI("http://a.example:80/")))
        assertFalse(DownloadRules.sameOrigin(URI("https://a.example/"), URI("https://a.example:8443/")))
        assertFalse(DownloadRules.sameOrigin(URI("https://a.example/"), URI("http://a.example/")))
        assertFalse(DownloadRules.sameOrigin(URI("https://a.example/"), URI("https://b.example/")))
        assertFalse(DownloadRules.sameOrigin(URI("https://a.example/"), URI("https://sub.a.example/")))
    }

    // The first URL

    @Test
    fun firstUrlTakesHttpAndHttps() {
        assertEquals(URI("https://example.com/f?a=1"), DownloadRules.firstUrl("https://example.com/f?a=1"))
        assertEquals(URI("http://example.com:8080/"), DownloadRules.firstUrl("http://example.com:8080/"))
    }

    @Test
    fun firstUrlRefusesOtherSchemesAndBadUrls() {
        for (url in listOf("file:///etc/passwd", "content://x/y", "data:text/plain,hi", "ftp://example.com/", "example.com/x", "https:///x", "http://exa mple.com/", "")) {
            failsWith(DownloadErrorCode.InvalidRequest) { DownloadRules.firstUrl(url) }
        }
    }

    // The redirects

    @Test
    fun aStatusThatIsNotARedirectGivesNoNextHop() {
        for (status in listOf(200, 204, 206, 300, 304, 305, 404, 500)) {
            assertNull(DownloadRules.nextHop(hop("https://a.example/x"), status, "https://a.example/y"))
        }
    }

    @Test
    fun eachRedirectStatusIsFollowed() {
        for (status in listOf(301, 302, 303, 307, 308)) {
            val next = DownloadRules.nextHop(hop("https://a.example/x"), status, "/y")!!
            assertEquals(URI("https://a.example/y"), next.url)
            assertEquals(1, next.redirects)
        }
    }

    @Test
    fun aRelativeLocationIsResolvedAgainstTheCurrentUrl() {
        assertEquals(URI("https://a.example/d/z"), DownloadRules.nextHop(hop("https://a.example/d/x"), 302, "z")!!.url)
        assertEquals(URI("https://a.example/z"), DownloadRules.nextHop(hop("https://a.example/d/x"), 302, "../z")!!.url)
        assertEquals(URI("https://b.example/z"), DownloadRules.nextHop(hop("https://a.example/d/x"), 302, "//b.example/z")!!.url)
        // A base URL with no path resolves as if its path is `/`.
        assertEquals(URI("https://a.example/z"), DownloadRules.nextHop(hop("https://a.example"), 302, "z")!!.url)
    }

    @Test
    fun theSameOriginKeepsTheCallerHeaders() {
        val next = DownloadRules.nextHop(hop("https://a.example/x"), 307, "https://A.example:443/y")!!
        assertEquals(headers, next.headers)
    }

    @Test
    fun aNewOriginDropsAllCallerHeaders() {
        for (location in listOf("http://b.example/y", "http://a.example:8080/y", "https://a.example/y")) {
            val next = DownloadRules.nextHop(hop("http://a.example/x"), 302, location)!!
            assertEquals(emptyList(), next.headers, location)
        }
    }

    @Test
    fun droppedHeadersStayDroppedOnAReturnToTheFirstOrigin() {
        val away = DownloadRules.nextHop(hop("https://a.example/x"), 302, "https://b.example/y")!!
        assertEquals(emptyList(), away.headers)
        val back = DownloadRules.nextHop(away, 302, "https://a.example/z")!!
        assertEquals(emptyList(), back.headers)
    }

    @Test
    fun httpsToHttpIsRefused() {
        failsWith(DownloadErrorCode.InsecureRedirect) {
            DownloadRules.nextHop(hop("https://a.example/x"), 302, "http://a.example/y")
        }
        failsWith(DownloadErrorCode.InsecureRedirect) {
            DownloadRules.nextHop(hop("https://a.example/x"), 301, "HTTP://b.example/y")
        }
    }

    @Test
    fun httpToHttpsIsFollowed() {
        assertEquals(URI("https://a.example/y"), DownloadRules.nextHop(hop("http://a.example/x"), 301, "https://a.example/y")!!.url)
    }

    @Test
    fun aRedirectToAnotherSchemeIsRefused() {
        for (location in listOf("file:///data/x", "content://x/y", "data:text/plain,hi", "javascript:alert(1)", "ftp://a.example/")) {
            failsWith(DownloadErrorCode.InsecureRedirect) { DownloadRules.nextHop(hop("http://a.example/x"), 302, location) }
        }
    }

    @Test
    fun aMissingOrBadLocationFails() {
        for (location in listOf(null, "", "   ", "http://exa mple.com/", "https:///nohost")) {
            failsWith(DownloadErrorCode.Network) { DownloadRules.nextHop(hop("https://a.example/x"), 302, location) }
        }
    }

    @Test
    fun tenRedirectsAreFollowedAndTheEleventhFails() {
        var current = hop("https://a.example/0")
        for (n in 1..10) {
            current = DownloadRules.nextHop(current, 302, "/$n")!!
            assertEquals(n, current.redirects)
        }
        failsWith(DownloadErrorCode.TooManyRedirects) { DownloadRules.nextHop(current, 302, "/11") }
        // The count does not stop a final answer after ten redirects.
        assertNull(DownloadRules.nextHop(current, 200, null))
    }

    // The file name

    @Test
    fun goodFileNamesPass() {
        for (name in listOf("a", "report.pdf", ".hidden", "..x", "x..", "naïve café.txt", "日本語.txt", "a".repeat(255), "é".repeat(127))) {
            DownloadRules.checkFileName(name)
        }
    }

    @Test
    fun badFileNamesFail() {
        val bad = listOf(
            "", ".", "..", "a/b", "/a", "a\\b", "a\u0000b", "a\nb", "a\tb", "a\u007Fb", "a\u0085b",
            "a".repeat(256), "é".repeat(128), "a\uD800b", ".x.${TOKEN}.ferrobase-part",
        )
        for (name in bad) {
            failsWith(DownloadErrorCode.InvalidName) { DownloadRules.checkFileName(name) }
        }
    }

    // The part file

    @Test
    fun thePartTokenIs128BitsInLowerCaseHex() {
        val bytes = ByteArray(16) { (it * 17).toByte() }
        assertEquals("00112233445566778899aabbccddeeff", DownloadRules.partToken(bytes))
        assertFailsWith<IllegalArgumentException> { DownloadRules.partToken(ByteArray(15)) }
    }

    @Test
    fun thePartFileNameHasTheFileNameAndTheToken() {
        assertEquals(".report.pdf.$TOKEN.ferrobase-part", DownloadRules.partFileName("report.pdf", TOKEN))
        assertTrue(DownloadRules.isPartFileName(DownloadRules.partFileName("report.pdf", TOKEN)))
    }

    @Test
    fun thePartFileNameOfALongNameStaysAt255BytesOnACodePoint() {
        val ascii = DownloadRules.partFileName("a".repeat(255), TOKEN)
        assertEquals(255, ascii.toByteArray(Charsets.UTF_8).size)
        assertTrue(ascii.endsWith(".$TOKEN.ferrobase-part"))
        assertTrue(DownloadRules.isPartFileName(ascii))
        val wide = DownloadRules.partFileName("é".repeat(127), TOKEN)
        assertTrue(wide.toByteArray(Charsets.UTF_8).size <= 255)
        assertEquals(wide, String(wide.toByteArray(Charsets.UTF_8), Charsets.UTF_8))
        assertTrue(wide.endsWith("é.$TOKEN.ferrobase-part"))
    }

    @Test
    fun isPartFileNameKnowsOnlyOurPartFiles() {
        val others = listOf(
            "report.pdf", ".report.pdf", ".report.part", ".report.7.part", ".report.$TOKEN.part",
            "report.$TOKEN.ferrobase-part", ".report.${TOKEN.drop(1)}.ferrobase-part",
            ".report.${TOKEN.uppercase()}.ferrobase-part", ".$TOKEN.ferrobase-part",
        )
        for (name in others) {
            assertFalse(DownloadRules.isPartFileName(name), name)
        }
    }

    // The sweep of stale part files

    private class FakeLock(val name: String)

    @Test
    fun theSweepDeletesOnlyAPartFileWhoseLockItGets() {
        val stale = ".a.$TOKEN.ferrobase-part"
        val liveHere = ".b.$TOKEN.ferrobase-part"
        val liveElsewhere = ".c.$TOKEN.ferrobase-part"
        val gone = ".d.$TOKEN.ferrobase-part"
        val events = mutableListOf<String>()
        DownloadRules.sweepStaleParts(
            listOf("report.pdf", ".x.7.part", stale, liveHere, liveElsewhere, gone),
            tryLock = { name ->
                events.add("try $name")
                when (name) {
                    stale -> FakeLock(name)
                    liveHere -> throw java.nio.channels.OverlappingFileLockException()
                    gone -> throw java.io.IOException("no such file")
                    else -> null
                }
            },
            delete = { name -> events.add("delete $name") },
            release = { lock -> events.add("release ${lock.name}") },
        )
        assertEquals(
            listOf("try $stale", "delete $stale", "release $stale", "try $liveHere", "try $liveElsewhere", "try $gone"),
            events,
        )
    }

    @Test
    fun theSweepReleasesTheLockWhenTheDeleteFails() {
        val stale = ".a.$TOKEN.ferrobase-part"
        val released = mutableListOf<String>()
        assertFailsWith<IllegalStateException> {
            DownloadRules.sweepStaleParts(
                listOf(stale),
                tryLock = { FakeLock(it) },
                delete = { throw IllegalStateException("disk") },
                release = { released.add(it.name) },
            )
        }
        assertEquals(listOf(stale), released)
    }

    // The request headers

    @Test
    fun identityEncodingIsAddedOnlyWhenTheCallerGaveNoAcceptEncoding() {
        assertTrue(DownloadRules.needsIdentityEncoding(listOf("Authorization", "X-Trace")))
        assertTrue(DownloadRules.needsIdentityEncoding(emptyList()))
        assertFalse(DownloadRules.needsIdentityEncoding(listOf("accept-encoding")))
        assertFalse(DownloadRules.needsIdentityEncoding(listOf("Accept-Encoding")))
    }

    // The content coding. The file holds the decoded body on both platforms: Android decodes gzip and deflate with
    // okio, URLSession decodes them on iOS. Each other coding fails on both, so the bytes are the same.

    @Test
    fun theContentCodingIsIdentityGzipOrDeflate() {
        for (value in listOf(null, "", "identity", " Identity ")) {
            assertEquals(DownloadRules.ContentCoding.Identity, DownloadRules.contentCodingOf(value), value)
        }
        assertEquals(DownloadRules.ContentCoding.Gzip, DownloadRules.contentCodingOf("gzip"))
        assertEquals(DownloadRules.ContentCoding.Gzip, DownloadRules.contentCodingOf("GZip"))
        assertEquals(DownloadRules.ContentCoding.Deflate, DownloadRules.contentCodingOf("deflate"))
        assertEquals(DownloadRules.ContentCoding.Gzip, DownloadRules.contentCodingOf("\tgzip\t"))
        for (value in listOf("br", "x-gzip", "gzip, deflate", "compress", "zstd", "gzip, identity", "gzip ,deflate", "gz\tip")) {
            val error = failsWith(DownloadErrorCode.Network) { DownloadRules.contentCodingOf(value) }
            assertEquals("Network: unsupported content encoding $value", error.message)
        }
    }

    // OkHttp's response.header() gives only the last of several header lines; iOS joins them with ", ". The rule
    // joins the lines in the same way, so two lines are a list of codings, and a list fails.
    @Test
    fun severalContentEncodingLinesAreAListOfCodings() {
        assertEquals(DownloadRules.ContentCoding.Identity, DownloadRules.contentCodingOf(emptyList()))
        assertEquals(DownloadRules.ContentCoding.Gzip, DownloadRules.contentCodingOf(listOf("gzip")))
        for ((lines, joined) in listOf(listOf("gzip", "identity") to "gzip, identity", listOf("gzip", "gzip") to "gzip, gzip")) {
            val error = failsWith(DownloadErrorCode.Network) { DownloadRules.contentCodingOf(lines) }
            assertEquals("Network: unsupported content encoding $joined", error.message)
        }
    }

    // The value from the server in the error text is at most 64 characters, so the JS error and the logs stay small.
    @Test
    fun theContentEncodingInTheErrorIsCutAt64Characters() {
        val error = failsWith(DownloadErrorCode.Network) { DownloadRules.contentCodingOf("x".repeat(100)) }
        assertEquals("Network: unsupported content encoding ${"x".repeat(64)}", error.message)
        // The cut is at a code point, not in a surrogate pair.
        val wide = failsWith(DownloadErrorCode.Network) { DownloadRules.contentCodingOf("😀".repeat(70)) }
        assertEquals("Network: unsupported content encoding ${"😀".repeat(64)}", wide.message)
    }

    // With a content coding, Content-Length is the coded size: the checks before the first byte are skipped and the
    // total of the progress is not known. maxBytes still counts the decoded bytes while the file is written.
    @Test
    fun aCodedBodyHasNoKnownTotal() {
        assertEquals(100L, DownloadRules.expectedTotal(100, DownloadRules.ContentCoding.Identity))
        assertEquals(-1L, DownloadRules.expectedTotal(-1, DownloadRules.ContentCoding.Identity))
        assertEquals(-1L, DownloadRules.expectedTotal(100, DownloadRules.ContentCoding.Gzip))
        assertEquals(-1L, DownloadRules.expectedTotal(100, DownloadRules.ContentCoding.Deflate))
    }

    // The numbers from JS

    @Test
    fun theIdIsAWholeNumber() {
        assertEquals(0L, DownloadRules.idOf(0.0))
        assertEquals(9007199254740991L, DownloadRules.idOf(9007199254740991.0))
        for (value in listOf(-1.0, 1.5, Double.NaN, Double.POSITIVE_INFINITY, 9007199254740992.0 * 2)) {
            failsWith(DownloadErrorCode.InvalidRequest) { DownloadRules.idOf(value) }
        }
    }

    @Test
    fun maxBytesIsAbsentOrNotNegative() {
        assertNull(DownloadRules.maxBytesOf(null))
        assertEquals(0L, DownloadRules.maxBytesOf(0.0))
        assertEquals(1000L, DownloadRules.maxBytesOf(1000.0))
        for (value in listOf(-1.0, 0.5, Double.NaN, Double.POSITIVE_INFINITY)) {
            failsWith(DownloadErrorCode.InvalidRequest) { DownloadRules.maxBytesOf(value) }
        }
    }

    // The limits

    @Test
    fun theContentLengthIsCheckedBeforeTheFirstByte() {
        DownloadRules.checkContentLength(length = 100, maxBytes = 100, usableSpace = 100)
        DownloadRules.checkContentLength(length = -1, maxBytes = 1, usableSpace = 0)
        DownloadRules.checkContentLength(length = 100, maxBytes = null, usableSpace = 1000)
        failsWith(DownloadErrorCode.TooLarge) { DownloadRules.checkContentLength(length = 101, maxBytes = 100, usableSpace = 1000) }
        failsWith(DownloadErrorCode.NoSpace) { DownloadRules.checkContentLength(length = 101, maxBytes = null, usableSpace = 100) }
    }

    @Test
    fun theCountIsCheckedWhileItWrites() {
        DownloadRules.checkReceived(received = 100, maxBytes = 100)
        DownloadRules.checkReceived(received = Long.MAX_VALUE, maxBytes = null)
        failsWith(DownloadErrorCode.TooLarge) { DownloadRules.checkReceived(received = 101, maxBytes = 100) }
    }

    @Test
    fun aStatusOtherThan2xxGivesHttpStatusWithTheCode() {
        DownloadRules.checkStatus(200)
        DownloadRules.checkStatus(299)
        for (status in listOf(199, 300, 304, 404, 500)) {
            val error = failsWith(DownloadErrorCode.HttpStatus) { DownloadRules.checkStatus(status) }
            assertTrue(error.message!!.startsWith("HttpStatus: $status "), error.message)
        }
    }

    // The progress

    @Test
    fun progressWithNoTotalIsEvery256KiB() {
        val gate = ProgressGate(total = -1)
        val step = 256L * 1024
        assertFalse(gate.shouldReport(step - 1))
        assertTrue(gate.shouldReport(step))
        assertFalse(gate.shouldReport(2 * step - 1))
        assertTrue(gate.shouldReport(2 * step + 5))
        assertFalse(gate.shouldReport(3 * step))
        assertTrue(gate.shouldReport(3 * step + 5))
    }

    @Test
    fun progressWithATotalIsEachWholePercentOr256KiB() {
        val gate = ProgressGate(total = 1000)
        assertFalse(gate.shouldReport(9))
        assertTrue(gate.shouldReport(10))
        assertFalse(gate.shouldReport(19))
        assertTrue(gate.shouldReport(35))
        assertFalse(gate.shouldReport(39))
        assertTrue(gate.shouldReport(1000))

        val big = ProgressGate(total = 100L * 1024 * 1024)
        assertTrue(big.shouldReport(256L * 1024))
        assertFalse(big.shouldReport(512L * 1024 - 1))
    }
}
