package com.margelo.nitro.ferrobase

import java.nio.CharBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction

// The pure rules of FerrobaseSave. This file has no Android import: the JVM build in native/android/rules-test
// compiles it with its unit tests. HybridFerrobaseSave.kt does the I/O (it resolves the paths and opens the file).
// All Kotlin code of the pod is in one package, so the types of these rules are nested in SaveRules.
object SaveRules {
    // The codes of the reject messages (`<Code>: <text>`), as FilesError of @ferrobase/client/files.
    enum class ErrorCode { InvalidPath, InvalidRequest, Busy, Io, Unsupported }

    class SaveException(val code: ErrorCode, text: String, cause: Throwable? = null) :
        Exception("${code.name}: $text", cause)

    const val MAX_NAME_BYTES = 255
    const val MAX_MIME_CHARS = 127
    const val COPY_BLOCK_BYTES = 64 * 1024
    private const val PART_SUFFIX = ".ferrobase-part"
    private const val DELETED_SUFFIX = " (deleted)"

    // RFC 6838 restricted-name: a letter or a digit, then letters, digits and `!#$&-^_.+`. ASCII only.
    private val MIME_TYPE = Regex("^[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*/[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*$")

    // The path from JS, before it is resolved: absolute, with no NUL and no `..` step. Then the module resolves it
    // (the symbolic links too) and calls checkCanonicalPath.
    fun checkRawPath(path: String) {
        if (!path.startsWith("/")) {
            throw SaveException(ErrorCode.InvalidPath, "the path is not absolute")
        }
        checkSteps(path)
    }

    // The resolved path (File.canonicalPath) against the resolved roots (the cache and the files directory of the
    // app). It must be strictly below a root, and it must not be a part file of a download: a running download owns
    // that file. The module checks after this that it is a regular file.
    fun checkCanonicalPath(canonical: String, roots: List<String>) {
        checkSteps(canonical)
        if (!canonical.startsWith("/")) {
            throw SaveException(ErrorCode.InvalidPath, "the path is not absolute")
        }
        val below = roots.any { root ->
            root.startsWith("/") && canonical.length > prefixOf(root).length && canonical.startsWith(prefixOf(root))
        }
        if (!below) {
            throw SaveException(ErrorCode.InvalidPath, "the path is not below the cache or the documents directory")
        }
        if (canonical.endsWith("/")) {
            throw SaveException(ErrorCode.InvalidPath, "the path is a directory")
        }
        if (canonical.substringAfterLast('/').endsWith(PART_SUFFIX)) {
            throw SaveException(ErrorCode.InvalidPath, "the path is a part file of a download")
        }
        // The module also checks the path of the open file (/proc/self/fd), which has this suffix when the name of
        // the file was removed. A file name with this end also fails.
        if (canonical.endsWith(DELETED_SUFFIX)) {
            throw SaveException(ErrorCode.InvalidPath, "the file name ends in ' (deleted)' or the file was deleted")
        }
    }

    // 1-255 bytes of UTF-8, not `.` or `..`, with no `/`, `\`, NUL or control character.
    fun checkSuggestedName(name: String) {
        if (name == "." || name == "..") {
            throw SaveException(ErrorCode.InvalidRequest, "the suggested name cannot be . or ..")
        }
        if (name.any { it == '/' || it == '\\' || Character.isISOControl(it) }) {
            throw SaveException(ErrorCode.InvalidRequest, "the suggested name has a separator or a control character")
        }
        val bytes = utf8Length(name)
            ?: throw SaveException(ErrorCode.InvalidRequest, "the suggested name is not valid Unicode")
        if (bytes < 1 || bytes > MAX_NAME_BYTES) {
            throw SaveException(ErrorCode.InvalidRequest, "the suggested name is not 1-$MAX_NAME_BYTES bytes of UTF-8")
        }
    }

    // `type/subtype` of RFC 6838 characters, with no parameters and no wildcard, at most 127 characters.
    fun checkMimeType(type: String) {
        if (type.length > MAX_MIME_CHARS || !MIME_TYPE.matches(type)) {
            throw SaveException(
                ErrorCode.InvalidRequest,
                "the MIME type is not a type/subtype of RFC 6838 characters, at most $MAX_MIME_CHARS characters"
            )
        }
    }

    private fun checkSteps(path: String) {
        if (path.contains('\u0000')) {
            throw SaveException(ErrorCode.InvalidPath, "the path has a NUL character")
        }
        if (path.split('/').any { it == ".." }) {
            throw SaveException(ErrorCode.InvalidPath, "the path has a .. step")
        }
    }

    private fun prefixOf(root: String): String = if (root.endsWith("/")) root else "$root/"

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
}
