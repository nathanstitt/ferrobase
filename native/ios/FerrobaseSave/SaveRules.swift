import Foundation

// The pure rules of FerrobaseSave, as android/.../SaveRules.kt: the same codes, path rule, name rule and MIME rule.
// This file uses Foundation only (no UIKit, no Nitro type): ios/rules-test/run.sh compiles it with its tests.
// HybridFerrobaseSave.swift does the I/O (it resolves the paths and copies the file). The pod has one Swift module
// for all the native modules, so the types of these rules are nested in SaveRules.
enum SaveRules {
    // The codes of the reject messages (`<Code>: <text>`), as FilesError of @ferrobase/client/files.
    enum ErrorCode: String {
        case invalidPath = "InvalidPath"
        case invalidRequest = "InvalidRequest"
        case busy = "Busy"
        case io = "Io"
        case unsupported = "Unsupported"
    }

    struct SaveError: Error, CustomStringConvertible {
        let code: ErrorCode
        let text: String

        init(_ code: ErrorCode, _ text: String) {
            self.code = code
            self.text = text
        }

        var message: String { "\(code.rawValue): \(text)" }
        var description: String { message }
    }

    static let maxNameBytes = 255
    static let maxMimeChars = 127
    private static let partSuffix = ".ferrobase-part"
    private static let deletedSuffix = " (deleted)"

    // The path from JS, before it is resolved: absolute, with no NUL and no `..` step. Then the module resolves it
    // (the symbolic links too, with realpath) and calls checkCanonicalPath.
    static func checkRawPath(_ path: String) throws {
        if !path.hasPrefix("/") {
            throw SaveError(.invalidPath, "the path is not absolute")
        }
        try checkSteps(path)
    }

    // The resolved path (realpath) against the resolved roots (the caches and the documents directory of the app).
    // It must be strictly below a root, and it must not be a part file of a download: a running download owns that
    // file. The module checks after this that it is a regular file.
    static func checkCanonicalPath(_ canonical: String, roots: [String]) throws {
        try checkSteps(canonical)
        if !canonical.hasPrefix("/") {
            throw SaveError(.invalidPath, "the path is not absolute")
        }
        // utf8 views compare bytes: a String compares by Unicode equivalence, and a path is bytes.
        let path = Array(canonical.utf8)
        let below = roots.contains { root in
            guard root.hasPrefix("/") else {
                return false
            }
            let prefix = Array((root.hasSuffix("/") ? root : root + "/").utf8)
            return path.count > prefix.count && path.starts(with: prefix)
        }
        if !below {
            throw SaveError(.invalidPath, "the path is not below the cache or the documents directory")
        }
        if canonical.hasSuffix("/") {
            throw SaveError(.invalidPath, "the path is a directory")
        }
        let name = canonical.split(separator: "/", omittingEmptySubsequences: false).last.map(String.init) ?? ""
        if Array(name.utf8).reversed().starts(with: Array(partSuffix.utf8).reversed()) {
            throw SaveError(.invalidPath, "the path is a part file of a download")
        }
        // As SaveRules.kt: Android's /proc/self/fd gives this suffix when the name of the open file was removed. A
        // file name with this end fails on both platforms.
        if Array(canonical.utf8).reversed().starts(with: Array(deletedSuffix.utf8).reversed()) {
            throw SaveError(.invalidPath, "the file name ends in ' (deleted)' or the file was deleted")
        }
    }

    // The picker state, iOS only (Android has no picker object). The module reads the flags from UIKit on the main
    // thread and asks these rules.

    // A dismiss call on the picker closes the picker itself only when it has no presented child. With a child, the
    // dismiss closes the child, and the picker stays on screen.
    static func marksSelfDismiss(hasPresentedChild: Bool) -> Bool {
        !hasPresentedChild
    }

    // In viewDidDisappear: the picker left the screen, and no delegate method will follow, when the picker did not
    // dismiss itself and it is dismissed or has no presenter. A dismiss by the picker itself (a pick or a cancel) is
    // followed by a delegate method, which can come late.
    static func reportsGone(dismissingItself: Bool, isBeingDismissed: Bool, hasPresenter: Bool) -> Bool {
        !dismissingItself && (isBeingDismissed || !hasPresenter)
    }

    // At a new save while a dialog is open: the open dialog is stale when its picker was shown and now has no
    // presenter and no window. Then no delegate method will come, and the new save settles it as saved false. While
    // the private copy is made there is no picker yet, so the dialog is not stale (Busy).
    static func isStalePicker(shown: Bool, hasPresenter: Bool, inWindow: Bool) -> Bool {
        shown && !hasPresenter && !inWindow
    }

    // 1-255 bytes of UTF-8, not `.` or `..`, with no `/`, `\`, NUL or control character. A Swift String is always
    // valid Unicode: the Nitro bridge puts U+FFFD in place of a bad UTF-8 sequence.
    static func checkSuggestedName(_ name: String) throws {
        if name == "." || name == ".." {
            throw SaveError(.invalidRequest, "the suggested name cannot be . or ..")
        }
        if name.unicodeScalars.contains(where: { $0 == "/" || $0 == "\\" || isControl($0) }) {
            throw SaveError(.invalidRequest, "the suggested name has a separator or a control character")
        }
        let bytes = name.utf8.count
        if bytes < 1 || bytes > maxNameBytes {
            throw SaveError(.invalidRequest, "the suggested name is not 1-\(maxNameBytes) bytes of UTF-8")
        }
    }

    // `type/subtype` of RFC 6838 characters, with no parameters and no wildcard, at most 127 characters.
    static func checkMimeType(_ type: String) throws {
        let scalars = Array(type.unicodeScalars)
        let parts = scalars.split(separator: "/", omittingEmptySubsequences: false)
        let valid = scalars.count <= maxMimeChars && parts.count == 2 && parts.allSatisfy(isRestrictedName)
        if !valid {
            throw SaveError(
                .invalidRequest,
                "the MIME type is not a type/subtype of RFC 6838 characters, at most \(maxMimeChars) characters"
            )
        }
    }

    private static func checkSteps(_ path: String) throws {
        if path.unicodeScalars.contains("\u{0}") {
            throw SaveError(.invalidPath, "the path has a NUL character")
        }
        if path.split(separator: "/", omittingEmptySubsequences: false).contains("..") {
            throw SaveError(.invalidPath, "the path has a .. step")
        }
    }

    // RFC 6838 restricted-name: a letter or a digit, then letters, digits and `!#$&-^_.+`. ASCII only.
    private static func isRestrictedName(_ name: ArraySlice<Unicode.Scalar>) -> Bool {
        guard let first = name.first, isAsciiAlphanumeric(first) else {
            return false
        }
        return name.dropFirst().allSatisfy { isAsciiAlphanumeric($0) || "!#$&-^_.+".unicodeScalars.contains($0) }
    }

    private static func isAsciiAlphanumeric(_ scalar: Unicode.Scalar) -> Bool {
        ("a"..."z").contains(scalar) || ("A"..."Z").contains(scalar) || ("0"..."9").contains(scalar)
    }

    // As Character.isISOControl in Java: U+0000-U+001F and U+007F-U+009F.
    private static func isControl(_ scalar: Unicode.Scalar) -> Bool {
        scalar.value < 0x20 || (0x7F...0x9F).contains(scalar.value)
    }
}
