package com.margelo.nitro.ferrobase

import com.margelo.nitro.ferrobase.SaveRules.ErrorCode
import com.margelo.nitro.ferrobase.SaveRules.SaveException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

private const val CACHE = "/data/user/0/app/cache"
private const val FILES = "/data/user/0/app/files"
private val ROOTS = listOf(CACHE, FILES)

class SaveRulesTest {
    private fun failsWith(code: ErrorCode, block: () -> Unit): SaveException {
        val error = assertFailsWith<SaveException> { block() }
        assertEquals(code, error.code)
        assertTrue(error.message!!.startsWith("${code.name}: "), error.message)
        return error
    }

    // The path from JS, before it is resolved

    @Test
    fun aRawPathIsAbsoluteWithNoNulAndNoParentStep() {
        SaveRules.checkRawPath("$CACHE/a.pdf")
        SaveRules.checkRawPath("$FILES/sub/a b.pdf")
        // A name that only starts with two dots is not a parent step.
        SaveRules.checkRawPath("$CACHE/..a")
        SaveRules.checkRawPath("$CACHE/a..")
    }

    @Test
    fun aRawPathThatIsEmptyOrRelativeFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("") }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("a.pdf") }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("cache/a.pdf") }
    }

    @Test
    fun aRawPathWithAParentStepFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("$CACHE/../files/a.pdf") }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("$CACHE/..") }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("/..") }
    }

    @Test
    fun aRawPathWithNulFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkRawPath("$CACHE/a.pdf\u0000.txt") }
    }

    // The resolved path

    @Test
    fun aCanonicalPathStrictlyBelowARootPasses() {
        SaveRules.checkCanonicalPath("$CACHE/a.pdf", ROOTS)
        SaveRules.checkCanonicalPath("$FILES/a.pdf", ROOTS)
        SaveRules.checkCanonicalPath("$FILES/sub/dir/a.pdf", ROOTS)
    }

    @Test
    fun theRootItselfFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath(CACHE, ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$FILES/", ROOTS) }
    }

    @Test
    fun aPathOutsideTheRootsFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("/data/user/0/app/databases/a.db", ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("/etc/hosts", ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("/", ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("", ROOTS) }
    }

    @Test
    fun aSiblingWithTheRootAsAPrefixFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("${CACHE}x/a.pdf", ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$CACHE-old/a.pdf", ROOTS) }
    }

    @Test
    fun aCanonicalPathWithAParentStepOrNulFails() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$CACHE/../files/a.pdf", ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$CACHE/a\u0000.pdf", ROOTS) }
    }

    @Test
    fun aPartFileOfADownloadFails() {
        val part = "$CACHE/.a.pdf.0123456789abcdef0123456789abcdef.ferrobase-part"
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath(part, ROOTS) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$FILES/sub/x.ferrobase-part", ROOTS) }
        // Only the end of the name counts.
        SaveRules.checkCanonicalPath("$FILES/x.ferrobase-part.pdf", ROOTS)
    }

    @Test
    fun aPathOfADeletedFileFails() {
        // /proc/self/fd gives this form for an open file whose name was removed.
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$CACHE/a.pdf (deleted)", ROOTS) }
        SaveRules.checkCanonicalPath("$CACHE/a (deleted).pdf", ROOTS)
    }

    @Test
    fun aRootWithAnEndSlashOrAnEmptyRootIsHandled() {
        SaveRules.checkCanonicalPath("$CACHE/a.pdf", listOf("$CACHE/"))
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$CACHE/", listOf("$CACHE/")) }
        // An empty root (a directory that is not known) allows nothing.
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("/a.pdf", listOf("")) }
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("$CACHE/a.pdf", emptyList()) }
    }

    @Test
    fun aRelativeRootAllowsNothing() {
        failsWith(ErrorCode.InvalidPath) { SaveRules.checkCanonicalPath("cache/a.pdf", listOf("cache")) }
    }

    // The suggested name

    @Test
    fun aSuggestedNameOf1To255BytesPasses() {
        SaveRules.checkSuggestedName("a")
        SaveRules.checkSuggestedName("Report 2026.pdf")
        SaveRules.checkSuggestedName("x".repeat(255))
        // U+00E9 is 2 bytes of UTF-8: 127 of them are 254 bytes.
        SaveRules.checkSuggestedName("\u00e9".repeat(127))
        SaveRules.checkSuggestedName("\uD83D\uDCC4.pdf")
    }

    @Test
    fun aSuggestedNameThatIsEmptyOrTooLongFails() {
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("x".repeat(256)) }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("\u00e9".repeat(128)) }
    }

    @Test
    fun aSuggestedNameWithASeparatorOrAControlCharacterFails() {
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a/b") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a\\b") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a\u0000b") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a\nb") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a\u007fb") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a\u0085b") }
    }

    @Test
    fun aSuggestedNameOfDotOrTwoDotsOrALoneSurrogateFails() {
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName(".") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("..") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkSuggestedName("a\uD800b") }
    }

    // The MIME type

    @Test
    fun aMimeTypeOfRfc6838CharactersPasses() {
        SaveRules.checkMimeType("application/pdf")
        SaveRules.checkMimeType("text/plain")
        SaveRules.checkMimeType("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        SaveRules.checkMimeType("image/svg+xml")
        SaveRules.checkMimeType("application/x-a!b#c\$d&e^f_g")
        SaveRules.checkMimeType("a/" + "b".repeat(125))
    }

    @Test
    fun aMimeTypeThatIsNotTypeSlashSubtypeFails() {
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("pdf") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("/pdf") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("application/") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("a/b/c") }
    }

    @Test
    fun aMimeTypeWithOtherCharactersFails() {
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("*/*") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("text/*") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("text/plain; charset=utf-8") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("text/pl ain") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("text/pl\u00e4in") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("text/plain\n") }
        // The first character of each part is a letter or a digit.
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("-text/plain") }
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("text/.plain") }
    }

    @Test
    fun aMimeTypeOfMoreThan127CharactersFails() {
        failsWith(ErrorCode.InvalidRequest) { SaveRules.checkMimeType("a/" + "b".repeat(126)) }
    }
}
