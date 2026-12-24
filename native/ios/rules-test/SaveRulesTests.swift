import Foundation

// The unit tests of SaveRules.swift, with the cases of android/rules-test (SaveRulesTest.kt). It is a plain program,
// not XCTest: run.sh compiles it with the rules file and runs it. Each failure is printed, and the exit code is 1 when
// a check fails.

private typealias ErrorCode = SaveRules.ErrorCode

private let cache = "/private/var/mobile/Containers/Data/Application/A/Library/Caches"
private let documents = "/private/var/mobile/Containers/Data/Application/A/Documents"
private let roots = [cache, documents]

private final class Checks {
    var count = 0
    var failures = 0

    func check(_ ok: Bool, _ what: @autoclosure () -> String, line: UInt) {
        count += 1
        if !ok {
            failures += 1
            print("FAIL line \(line): \(what())")
        }
    }
}

private let checks = Checks()

private func isTrue(_ value: Bool, line: UInt = #line) {
    checks.check(value, "expected true", line: line)
}

private func isFalse(_ value: Bool, line: UInt = #line) {
    checks.check(!value, "expected false", line: line)
}

private func passes(_ what: String = "", line: UInt = #line, _ body: () throws -> Void) {
    do {
        try body()
        checks.check(true, "", line: line)
    } catch {
        checks.check(false, "expected no error, got \(error) \(what)", line: line)
    }
}

private func failsWith(_ code: ErrorCode, line: UInt = #line, _ body: () throws -> Void) {
    do {
        try body()
        checks.check(false, "expected \(code.rawValue), got no error", line: line)
    } catch let error as SaveRules.SaveError {
        checks.check(error.code == code, "expected \(code.rawValue), got \(error.code.rawValue)", line: line)
        checks.check(
            error.message.hasPrefix("\(code.rawValue): "), "the message \(error.message) has no code prefix", line: line
        )
    } catch {
        checks.check(false, "expected \(code.rawValue), got \(error)", line: line)
    }
}

private let cases: [(String, () -> Void)] = [
    // The path from JS, before it is resolved
    ("aRawPathIsAbsoluteWithNoNulAndNoParentStep", {
        passes { try SaveRules.checkRawPath("\(cache)/a.pdf") }
        passes { try SaveRules.checkRawPath("\(documents)/sub/a b.pdf") }
        // A name that only starts with two dots is not a parent step.
        passes { try SaveRules.checkRawPath("\(cache)/..a") }
        passes { try SaveRules.checkRawPath("\(cache)/a..") }
    }),
    ("aRawPathThatIsEmptyOrRelativeFails", {
        failsWith(.invalidPath) { try SaveRules.checkRawPath("") }
        failsWith(.invalidPath) { try SaveRules.checkRawPath("a.pdf") }
        failsWith(.invalidPath) { try SaveRules.checkRawPath("Library/a.pdf") }
    }),
    ("aRawPathWithAParentStepFails", {
        failsWith(.invalidPath) { try SaveRules.checkRawPath("\(cache)/../Documents/a.pdf") }
        failsWith(.invalidPath) { try SaveRules.checkRawPath("\(cache)/..") }
        failsWith(.invalidPath) { try SaveRules.checkRawPath("/..") }
    }),
    ("aRawPathWithNulFails", {
        failsWith(.invalidPath) { try SaveRules.checkRawPath("\(cache)/a.pdf\u{0}.txt") }
    }),

    // The resolved path
    ("aCanonicalPathStrictlyBelowARootPasses", {
        passes { try SaveRules.checkCanonicalPath("\(cache)/a.pdf", roots: roots) }
        passes { try SaveRules.checkCanonicalPath("\(documents)/a.pdf", roots: roots) }
        passes { try SaveRules.checkCanonicalPath("\(documents)/sub/dir/a.pdf", roots: roots) }
    }),
    ("theRootItselfFails", {
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath(cache, roots: roots) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(documents)/", roots: roots) }
    }),
    ("aPathOutsideTheRootsFails", {
        failsWith(.invalidPath) {
            try SaveRules.checkCanonicalPath("/private/var/mobile/Containers/Data/Application/A/tmp/a", roots: roots)
        }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("/etc/hosts", roots: roots) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("/", roots: roots) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("", roots: roots) }
    }),
    ("aSiblingWithTheRootAsAPrefixFails", {
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)x/a.pdf", roots: roots) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)-old/a.pdf", roots: roots) }
    }),
    ("aCanonicalPathWithAParentStepOrNulFails", {
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)/../Documents/a.pdf", roots: roots) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)/a\u{0}.pdf", roots: roots) }
    }),
    ("aPartFileOfADownloadFails", {
        let part = "\(cache)/.a.pdf.0123456789abcdef0123456789abcdef.ferrobase-part"
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath(part, roots: roots) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(documents)/sub/x.ferrobase-part", roots: roots) }
        // Only the end of the name counts.
        passes { try SaveRules.checkCanonicalPath("\(documents)/x.ferrobase-part.pdf", roots: roots) }
    }),
    ("aPathOfADeletedFileFails", {
        // Linux's /proc/self/fd gives this form for an open file whose name was removed. The rule is the same on both
        // platforms.
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)/a.pdf (deleted)", roots: roots) }
        passes { try SaveRules.checkCanonicalPath("\(cache)/a (deleted).pdf", roots: roots) }
    }),
    ("aRootWithAnEndSlashOrAnEmptyRootIsHandled", {
        passes { try SaveRules.checkCanonicalPath("\(cache)/a.pdf", roots: ["\(cache)/"]) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)/", roots: ["\(cache)/"]) }
        // An empty root (a directory that is not known) allows nothing.
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("/a.pdf", roots: [""]) }
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("\(cache)/a.pdf", roots: []) }
    }),
    ("aRelativeRootAllowsNothing", {
        failsWith(.invalidPath) { try SaveRules.checkCanonicalPath("Library/a.pdf", roots: ["Library"]) }
    }),

    // The picker state (iOS only: these rules decide from the flags that UIKit gives)
    ("onlyADismissOfThePickerItselfMarksASelfDismiss", {
        isTrue(SaveRules.marksSelfDismiss(hasPresentedChild: false))
        // The picker dismisses a child that it presented: it stays on screen.
        isFalse(SaveRules.marksSelfDismiss(hasPresentedChild: true))
    }),
    ("goneIsReportedOnlyForADismissThatThePickerDidNotStart", {
        isTrue(SaveRules.reportsGone(dismissingItself: false, isBeingDismissed: true, hasPresenter: true))
        isTrue(SaveRules.reportsGone(dismissingItself: false, isBeingDismissed: false, hasPresenter: false))
        isFalse(SaveRules.reportsGone(dismissingItself: true, isBeingDismissed: true, hasPresenter: false))
        isFalse(SaveRules.reportsGone(dismissingItself: true, isBeingDismissed: false, hasPresenter: false))
        // Another controller covers the picker: it is still presented.
        isFalse(SaveRules.reportsGone(dismissingItself: false, isBeingDismissed: false, hasPresenter: true))
    }),
    ("aShownPickerWithNoPresenterAndNoWindowIsStale", {
        isTrue(SaveRules.isStalePicker(shown: true, hasPresenter: false, inWindow: false))
        isFalse(SaveRules.isStalePicker(shown: true, hasPresenter: true, inWindow: false))
        isFalse(SaveRules.isStalePicker(shown: true, hasPresenter: false, inWindow: true))
        isFalse(SaveRules.isStalePicker(shown: true, hasPresenter: true, inWindow: true))
        // While the private copy is made, there is no picker yet: the save is Busy.
        isFalse(SaveRules.isStalePicker(shown: false, hasPresenter: false, inWindow: false))
    }),

    // The suggested name
    ("aSuggestedNameOf1To255BytesPasses", {
        passes { try SaveRules.checkSuggestedName("a") }
        passes { try SaveRules.checkSuggestedName("Report 2026.pdf") }
        passes { try SaveRules.checkSuggestedName(String(repeating: "x", count: 255)) }
        // U+00E9 is 2 bytes of UTF-8: 127 of them are 254 bytes.
        passes { try SaveRules.checkSuggestedName(String(repeating: "\u{e9}", count: 127)) }
        passes { try SaveRules.checkSuggestedName("\u{1F4C4}.pdf") }
    }),
    ("aSuggestedNameThatIsEmptyOrTooLongFails", {
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName(String(repeating: "x", count: 256)) }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName(String(repeating: "\u{e9}", count: 128)) }
    }),
    ("aSuggestedNameWithASeparatorOrAControlCharacterFails", {
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("a/b") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("a\\b") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("a\u{0}b") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("a\nb") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("a\u{7f}b") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("a\u{85}b") }
    }),
    ("aSuggestedNameOfDotOrTwoDotsFails", {
        // A Swift String has no lone surrogate (the Nitro bridge puts U+FFFD in its place), so that case of
        // SaveRulesTest.kt is not here.
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName(".") }
        failsWith(.invalidRequest) { try SaveRules.checkSuggestedName("..") }
    }),

    // The MIME type
    ("aMimeTypeOfRfc6838CharactersPasses", {
        passes { try SaveRules.checkMimeType("application/pdf") }
        passes { try SaveRules.checkMimeType("text/plain") }
        passes { try SaveRules.checkMimeType("application/vnd.openxmlformats-officedocument.wordprocessingml.document") }
        passes { try SaveRules.checkMimeType("image/svg+xml") }
        passes { try SaveRules.checkMimeType("application/x-a!b#c$d&e^f_g") }
        passes { try SaveRules.checkMimeType("a/" + String(repeating: "b", count: 125)) }
    }),
    ("aMimeTypeThatIsNotTypeSlashSubtypeFails", {
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("pdf") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("/pdf") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("application/") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("a/b/c") }
    }),
    ("aMimeTypeWithOtherCharactersFails", {
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("*/*") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("text/*") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("text/plain; charset=utf-8") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("text/pl ain") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("text/pl\u{e4}in") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("text/plain\n") }
        // The first character of each part is a letter or a digit.
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("-text/plain") }
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("text/.plain") }
    }),
    ("aMimeTypeOfMoreThan127CharactersFails", {
        failsWith(.invalidRequest) { try SaveRules.checkMimeType("a/" + String(repeating: "b", count: 126)) }
    }),
]

@main
enum SaveRulesTests {
    static func main() {
        var failedCases: [String] = []
        for (name, run) in cases {
            let before = checks.failures
            run()
            if checks.failures > before {
                failedCases.append(name)
                print("FAILED \(name)")
            }
        }
        print("\(cases.count) cases, \(checks.count) checks, \(failedCases.count) failed cases, \(checks.failures) failed checks")
        exit(checks.failures == 0 ? 0 : 1)
    }
}
