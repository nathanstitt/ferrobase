import Foundation

// The unit tests of DownloadRules.swift, with the cases of android/rules-test (DownloadRulesTest.kt). It is a plain
// program, not XCTest, so a CLI run needs no Xcode project: run.sh compiles it with the rules file and runs it. Each
// failure is printed, and the exit code is 1 when a check fails.

private typealias Origin = DownloadRules.Origin
private typealias Hop = DownloadRules.Hop
private typealias ProgressGate = DownloadRules.ProgressGate

private let token = "0123456789abcdef0123456789abcdef"

// A request header of the tests. The rules keep the header type of the caller.
private struct TestHeader: Equatable {
    let name: String
    let value: String
}

private let headers = [TestHeader(name: "Authorization", value: "Bearer x"), TestHeader(name: "X-Trace", value: "1")]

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

private func isTrue(_ value: Bool, _ what: String = "", line: UInt = #line) {
    checks.check(value, "expected true \(what)", line: line)
}

private func isFalse(_ value: Bool, _ what: String = "", line: UInt = #line) {
    checks.check(!value, "expected false \(what)", line: line)
}

private func equal<T: Equatable>(_ actual: T, _ expected: T, _ what: String = "", line: UInt = #line) {
    checks.check(actual == expected, "expected \(expected), got \(actual) \(what)", line: line)
}

private func url(_ text: String) -> URL {
    URL(string: text)!
}

private func hop(_ text: String, redirects: Int = 0) -> Hop<TestHeader> {
    Hop(url: url(text), headers: headers, redirects: redirects)
}

// Runs body and gives its value, or nil (a failed check) when it throws.
@discardableResult
private func passes<T>(_ what: String = "", line: UInt = #line, _ body: () throws -> T) -> T? {
    do {
        return try body()
    } catch {
        checks.check(false, "unexpected error \(error) \(what)", line: line)
        return nil
    }
}

// Runs body and checks that it throws a DownloadError with this code and the message `<Code>: <text>`.
@discardableResult
private func failsWith<T>(_ code: DownloadErrorCode, _ what: String = "", line: UInt = #line, _ body: () throws -> T)
    -> DownloadError?
{
    do {
        let value = try body()
        checks.check(false, "expected \(code.rawValue), got \(value) \(what)", line: line)
        return nil
    } catch let error as DownloadError {
        checks.check(error.code == code, "expected \(code.rawValue), got \(error.message) \(what)", line: line)
        checks.check(error.message.hasPrefix("\(code.rawValue): "), "bad message \(error.message) \(what)", line: line)
        return error
    } catch {
        checks.check(false, "expected \(code.rawValue), got the error \(error) \(what)", line: line)
        return nil
    }
}

private func next(_ current: Hop<TestHeader>, _ status: Int, _ location: String?, line: UInt = #line)
    -> Hop<TestHeader>?
{
    passes("nextHop \(status) \(location ?? "nil")", line: line) {
        try DownloadRules.nextHop(current, status: status, location: location)
    } ?? nil
}

private func utf8Count(_ text: String) -> Int {
    text.utf8.count
}

private let cases: [(String, () -> Void)] = [
    // The origin

    ("originIsSchemeHostAndEffectivePortInLowerCase", {
        equal(DownloadRules.originOf(url("HTTPS://Example.COM/a")), Origin(scheme: "https", host: "example.com", port: 443))
        equal(DownloadRules.originOf(url("http://example.com")), Origin(scheme: "http", host: "example.com", port: 80))
        equal(DownloadRules.originOf(url("http://example.com:8080/")), Origin(scheme: "http", host: "example.com", port: 8080))
    }),

    ("sameOriginComparesTheEffectivePort", {
        isTrue(DownloadRules.sameOrigin(url("https://a.example/x"), url("https://A.EXAMPLE:443/y?q")))
        isTrue(DownloadRules.sameOrigin(url("http://a.example/"), url("http://a.example:80/")))
        isFalse(DownloadRules.sameOrigin(url("https://a.example/"), url("https://a.example:8443/")))
        isFalse(DownloadRules.sameOrigin(url("https://a.example/"), url("http://a.example/")))
        isFalse(DownloadRules.sameOrigin(url("https://a.example/"), url("https://b.example/")))
        isFalse(DownloadRules.sameOrigin(url("https://a.example/"), url("https://sub.a.example/")))
    }),

    // The first URL

    ("firstUrlTakesHttpAndHttps", {
        equal(passes { try DownloadRules.firstUrl("https://example.com/f?a=1") }, url("https://example.com/f?a=1"))
        equal(passes { try DownloadRules.firstUrl("http://example.com:8080/") }, url("http://example.com:8080/"))
    }),

    ("firstUrlRefusesOtherSchemesAndBadUrls", {
        let bad = [
            "file:///etc/passwd", "content://x/y", "data:text/plain,hi", "ftp://example.com/", "example.com/x",
            "https:///x", "http://exa mple.com/", "",
        ]
        for text in bad {
            failsWith(.invalidRequest, text) { try DownloadRules.firstUrl(text) }
        }
    }),

    // The redirects

    ("aStatusThatIsNotARedirectGivesNoNextHop", {
        for status in [200, 204, 206, 300, 304, 305, 404, 500] {
            isTrue(next(hop("https://a.example/x"), status, "https://a.example/y") == nil, "\(status)")
        }
    }),

    ("eachRedirectStatusIsFollowed", {
        for status in [301, 302, 303, 307, 308] {
            let hop = next(hop("https://a.example/x"), status, "/y")
            equal(hop?.url.absoluteString, "https://a.example/y", "\(status)")
            equal(hop?.redirects, 1, "\(status)")
        }
    }),

    ("aRelativeLocationIsResolvedAgainstTheCurrentUrl", {
        equal(next(hop("https://a.example/d/x"), 302, "z")?.url.absoluteString, "https://a.example/d/z")
        equal(next(hop("https://a.example/d/x"), 302, "../z")?.url.absoluteString, "https://a.example/z")
        equal(next(hop("https://a.example/d/x"), 302, "//b.example/z")?.url.absoluteString, "https://b.example/z")
        // A base URL with no path resolves as if its path is `/`.
        equal(next(hop("https://a.example"), 302, "z")?.url.absoluteString, "https://a.example/z")
    }),

    ("theSameOriginKeepsTheCallerHeaders", {
        equal(next(hop("https://a.example/x"), 307, "https://A.example:443/y")?.headers, headers)
    }),

    ("aNewOriginDropsAllCallerHeaders", {
        for location in ["http://b.example/y", "http://a.example:8080/y", "https://a.example/y"] {
            equal(next(hop("http://a.example/x"), 302, location)?.headers, [], location)
        }
    }),

    ("droppedHeadersStayDroppedOnAReturnToTheFirstOrigin", {
        let away = next(hop("https://a.example/x"), 302, "https://b.example/y")
        equal(away?.headers, [])
        if let away {
            equal(next(away, 302, "https://a.example/z")?.headers, [])
        }
    }),

    ("httpsToHttpIsRefused", {
        failsWith(.insecureRedirect) { try DownloadRules.nextHop(hop("https://a.example/x"), status: 302, location: "http://a.example/y") }
        failsWith(.insecureRedirect) { try DownloadRules.nextHop(hop("https://a.example/x"), status: 301, location: "HTTP://b.example/y") }
    }),

    ("httpToHttpsIsFollowed", {
        equal(next(hop("http://a.example/x"), 301, "https://a.example/y")?.url.absoluteString, "https://a.example/y")
    }),

    ("aRedirectToAnotherSchemeIsRefused", {
        for location in ["file:///data/x", "content://x/y", "data:text/plain,hi", "javascript:alert(1)", "ftp://a.example/"] {
            failsWith(.insecureRedirect, location) {
                try DownloadRules.nextHop(hop("http://a.example/x"), status: 302, location: location)
            }
        }
    }),

    ("aMissingOrBadLocationFails", {
        for location in [nil, "", "   ", "http://exa mple.com/", "https:///nohost"] as [String?] {
            failsWith(.network, location ?? "nil") {
                try DownloadRules.nextHop(hop("https://a.example/x"), status: 302, location: location)
            }
        }
    }),

    ("tenRedirectsAreFollowedAndTheEleventhFails", {
        var current = hop("https://a.example/0")
        for n in 1...10 {
            guard let hop = next(current, 302, "/\(n)") else {
                isTrue(false, "no hop for redirect \(n)")
                return
            }
            equal(hop.redirects, n)
            current = hop
        }
        failsWith(.tooManyRedirects) { try DownloadRules.nextHop(current, status: 302, location: "/11") }
        // The count does not stop a final answer after ten redirects.
        isTrue(next(current, 200, nil) == nil)
    }),

    // The file name

    ("goodFileNamesPass", {
        let good = [
            "a", "report.pdf", ".hidden", "..x", "x..", "naïve café.txt", "日本語.txt", String(repeating: "a", count: 255),
            String(repeating: "é", count: 127),
        ]
        for name in good {
            passes(name) { try DownloadRules.checkFileName(name) }
        }
    }),

    ("badFileNamesFail", {
        // Kotlin also has "a\uD800b" (a lone surrogate). A Swift String cannot hold one: the Nitro bridge gives
        // U+FFFD in its place, and that is a good name.
        let bad = [
            "", ".", "..", "a/b", "/a", "a\\b", "a\u{0000}b", "a\nb", "a\tb", "a\u{007F}b", "a\u{0085}b",
            String(repeating: "a", count: 256), String(repeating: "é", count: 128), ".x.\(token).ferrobase-part",
        ]
        for name in bad {
            failsWith(.invalidName, name.debugDescription) { try DownloadRules.checkFileName(name) }
        }
    }),

    // The part file

    ("thePartTokenIs128BitsInLowerCaseHex", {
        let bytes = (0..<16).map { UInt8(truncatingIfNeeded: $0 * 17) }
        equal(DownloadRules.partToken(bytes), "00112233445566778899aabbccddeeff")
        isTrue(DownloadRules.partToken([UInt8](repeating: 0, count: 15)) == nil)
        isTrue(DownloadRules.partToken([UInt8](repeating: 0, count: 17)) == nil)
    }),

    ("thePartFileNameHasTheFileNameAndTheToken", {
        equal(DownloadRules.partFileName("report.pdf", token: token), ".report.pdf.\(token).ferrobase-part")
        isTrue(DownloadRules.isPartFileName(DownloadRules.partFileName("report.pdf", token: token)))
    }),

    ("thePartFileNameOfALongNameStaysAt255BytesOnACodePoint", {
        let ascii = DownloadRules.partFileName(String(repeating: "a", count: 255), token: token)
        equal(utf8Count(ascii), 255)
        isTrue(ascii.hasSuffix(".\(token).ferrobase-part"))
        isTrue(DownloadRules.isPartFileName(ascii))
        let wide = DownloadRules.partFileName(String(repeating: "é", count: 127), token: token)
        isTrue(utf8Count(wide) <= 255)
        equal(String(decoding: Array(wide.utf8), as: UTF8.self), wide)
        isTrue(wide.hasSuffix("é.\(token).ferrobase-part"))
    }),

    ("isPartFileNameKnowsOnlyOurPartFiles", {
        let others = [
            "report.pdf", ".report.pdf", ".report.part", ".report.7.part", ".report.\(token).part",
            "report.\(token).ferrobase-part", ".report.\(token.dropFirst()).ferrobase-part",
            ".report.\(token.uppercased()).ferrobase-part", ".\(token).ferrobase-part",
        ]
        for name in others {
            isFalse(DownloadRules.isPartFileName(name), name)
        }
    }),

    // The sweep of stale part files

    ("theSweepDeletesOnlyAPartFileWhoseLockItGets", {
        let stale = ".a.\(token).ferrobase-part"
        // Held by this process (another instance), by another process, or gone: tryLock gives nil for each.
        let liveHere = ".b.\(token).ferrobase-part"
        let liveElsewhere = ".c.\(token).ferrobase-part"
        let gone = ".d.\(token).ferrobase-part"
        var events: [String] = []
        DownloadRules.sweepStaleParts(
            ["report.pdf", ".x.7.part", stale, liveHere, liveElsewhere, gone],
            tryLock: { name in
                events.append("try \(name)")
                return name == stale ? name : nil
            },
            delete: { name in events.append("delete \(name)") },
            release: { lock in events.append("release \(lock)") }
        )
        equal(events, ["try \(stale)", "delete \(stale)", "release \(stale)", "try \(liveHere)", "try \(liveElsewhere)", "try \(gone)"])
    }),

    ("theSweepReleasesTheLockWhenTheDeleteFails", {
        struct DiskError: Error {}
        let stale = ".a.\(token).ferrobase-part"
        var released: [String] = []
        var threw = false
        do {
            try DownloadRules.sweepStaleParts(
                [stale],
                tryLock: { $0 },
                delete: { _ in throw DiskError() },
                release: { released.append($0) }
            )
        } catch is DiskError {
            threw = true
        } catch {}
        isTrue(threw)
        equal(released, [stale])
    }),

    // The request headers

    ("identityEncodingIsAddedOnlyWhenTheCallerGaveNoAcceptEncoding", {
        isTrue(DownloadRules.needsIdentityEncoding(["Authorization", "X-Trace"]))
        isTrue(DownloadRules.needsIdentityEncoding([]))
        isFalse(DownloadRules.needsIdentityEncoding(["accept-encoding"]))
        isFalse(DownloadRules.needsIdentityEncoding(["Accept-Encoding"]))
    }),

    // Android checks a header with OkHttp's Headers.Builder. iOS has its own rule with the same result.
    ("aHeaderHasATokenNameAndAVisibleValue", {
        passes { try DownloadRules.checkHeader(name: "Authorization", value: "Bearer x") }
        passes { try DownloadRules.checkHeader(name: "X-A", value: "") }
        passes { try DownloadRules.checkHeader(name: "X-A", value: "a\tb ~!") }
        let bad: [(String, String)] = [
            ("", "x"), ("X A", "x"), ("X\nA", "x"), ("Xé", "x"), ("X\u{7F}", "x"),
            ("X-A", "a\r\nX-B: c"), ("X-A", "a\nb"), ("X-A", "a\u{0000}b"), ("X-A", "é"), ("X-A", "a\u{7F}"),
        ]
        for (name, value) in bad {
            failsWith(.invalidRequest, "\(name.debugDescription): \(value.debugDescription)") {
                try DownloadRules.checkHeader(name: name, value: value)
            }
        }
    }),

    // Android gives body.contentType() of OkHttp as `type/subtype`. iOS parses Content-Type with the same rule, not
    // URLResponse.mimeType, which can guess a type that the server did not send.
    ("theMimeTypeIsTypeAndSubtypeOfAValidContentType", {
        equal(DownloadRules.mimeTypeOf("application/pdf"), "application/pdf")
        equal(DownloadRules.mimeTypeOf("Text/HTML; charset=UTF-8"), "text/html")
        equal(DownloadRules.mimeTypeOf("text/plain;charset=\"utf-8\""), "text/plain")
        equal(DownloadRules.mimeTypeOf("text/plain;"), "text/plain")
        equal(DownloadRules.mimeTypeOf("application/vnd.api+json;a=b; c=d"), "application/vnd.api+json")
        for text in [nil, "", "text", "text/", "/plain", "text/plain garbage", "text/plain; charset", "text /plain"] as [String?] {
            isTrue(DownloadRules.mimeTypeOf(text) == nil, text ?? "nil")
        }
    }),

    // The content coding. The file holds the decoded body on both platforms: URLSession decodes gzip and deflate,
    // Android decodes them with okio. Each other coding fails on both, so the bytes are the same.
    ("theContentCodingIsIdentityGzipOrDeflate", {
        for text in [nil, "", "identity", " Identity "] as [String?] {
            equal(passes { try DownloadRules.contentCodingOf(text) }, .identity, text ?? "nil")
        }
        equal(passes { try DownloadRules.contentCodingOf("gzip") }, .gzip)
        equal(passes { try DownloadRules.contentCodingOf("GZip") }, .gzip)
        equal(passes { try DownloadRules.contentCodingOf("deflate") }, .deflate)
        equal(passes { try DownloadRules.contentCodingOf("\tgzip\t") }, .gzip)
        // value(forHTTPHeaderField:) joins several header lines with ", ", so two lines are a list and fail.
        let bad = ["br", "x-gzip", "gzip, deflate", "compress", "zstd", "gzip, identity", "gzip, gzip", "gzip ,deflate", "gz\tip"]
        for text in bad {
            let error = failsWith(.network, text.debugDescription) { try DownloadRules.contentCodingOf(text) }
            equal(error?.message, "Network: unsupported content encoding \(text)")
        }
    }),

    // The value from the server in the error text is at most 64 characters (code points), so the JS error and the
    // logs stay small.
    ("theContentEncodingInTheErrorIsCutAt64Characters", {
        let long = failsWith(.network) { try DownloadRules.contentCodingOf(String(repeating: "x", count: 100)) }
        equal(long?.message, "Network: unsupported content encoding \(String(repeating: "x", count: 64))")
        let wide = failsWith(.network) { try DownloadRules.contentCodingOf(String(repeating: "😀", count: 70)) }
        equal(wide?.message, "Network: unsupported content encoding \(String(repeating: "😀", count: 64))")
    }),

    // With a content coding, Content-Length is the coded size: the checks before the first byte are skipped and
    // the total of the progress is not known. maxBytes still counts the decoded bytes while the file is written.
    ("aCodedBodyHasNoKnownTotal", {
        equal(DownloadRules.expectedTotal(100, coding: .identity), 100)
        equal(DownloadRules.expectedTotal(-1, coding: .identity), -1)
        equal(DownloadRules.expectedTotal(100, coding: .gzip), -1)
        equal(DownloadRules.expectedTotal(100, coding: .deflate), -1)
    }),

    // The numbers from JS

    ("theIdIsAWholeNumber", {
        equal(passes { try DownloadRules.idOf(0) }, 0)
        equal(passes { try DownloadRules.idOf(9007199254740991) }, 9007199254740991)
        for value in [-1, 1.5, Double.nan, Double.infinity, 9007199254740992.0 * 2] {
            failsWith(.invalidRequest, "\(value)") { try DownloadRules.idOf(value) }
        }
    }),

    ("maxBytesIsAbsentOrNotNegative", {
        let absent = passes { try DownloadRules.maxBytesOf(nil) }
        isTrue(absent != nil && absent! == nil)
        equal(passes { try DownloadRules.maxBytesOf(0) }, 0)
        equal(passes { try DownloadRules.maxBytesOf(1000) }, 1000)
        // Kotlin's toLong() gives Long.MAX_VALUE for a value past it; Int64(_:) would trap.
        equal(passes { try DownloadRules.maxBytesOf(1e300) }, Int64.max)
        for value in [-1, 0.5, Double.nan, Double.infinity] {
            failsWith(.invalidRequest, "\(value)") { try DownloadRules.maxBytesOf(value) }
        }
    }),

    // The limits

    ("theContentLengthIsCheckedBeforeTheFirstByte", {
        passes { try DownloadRules.checkContentLength(100, maxBytes: 100, freeSpace: { 100 }) }
        passes { try DownloadRules.checkContentLength(-1, maxBytes: 1, freeSpace: { 0 }) }
        passes { try DownloadRules.checkContentLength(100, maxBytes: nil, freeSpace: { 1000 }) }
        failsWith(.tooLarge) { try DownloadRules.checkContentLength(101, maxBytes: 100, freeSpace: { 1000 }) }
        failsWith(.noSpace) { try DownloadRules.checkContentLength(101, maxBytes: nil, freeSpace: { 100 }) }
    }),

    ("theCountIsCheckedWhileItWrites", {
        passes { try DownloadRules.checkReceived(100, maxBytes: 100) }
        passes { try DownloadRules.checkReceived(Int64.max, maxBytes: nil) }
        failsWith(.tooLarge) { try DownloadRules.checkReceived(101, maxBytes: 100) }
    }),

    ("aStatusOtherThan2xxGivesHttpStatusWithTheCode", {
        passes { try DownloadRules.checkStatus(200) }
        passes { try DownloadRules.checkStatus(299) }
        for status in [199, 300, 304, 404, 500] {
            let error = failsWith(.httpStatus, "\(status)") { try DownloadRules.checkStatus(status) }
            isTrue(error?.message.hasPrefix("HttpStatus: \(status) ") == true, error?.message ?? "")
        }
    }),

    // The progress

    ("progressWithNoTotalIsEvery256KiB", {
        let gate = ProgressGate(total: -1)
        let step: Int64 = 256 * 1024
        isFalse(gate.shouldReport(step - 1))
        isTrue(gate.shouldReport(step))
        isFalse(gate.shouldReport(2 * step - 1))
        isTrue(gate.shouldReport(2 * step + 5))
        isFalse(gate.shouldReport(3 * step))
        isTrue(gate.shouldReport(3 * step + 5))
    }),

    ("progressWithATotalIsEachWholePercentOr256KiB", {
        let gate = ProgressGate(total: 1000)
        isFalse(gate.shouldReport(9))
        isTrue(gate.shouldReport(10))
        isFalse(gate.shouldReport(19))
        isTrue(gate.shouldReport(35))
        isFalse(gate.shouldReport(39))
        isTrue(gate.shouldReport(1000))

        let big = ProgressGate(total: 100 * 1024 * 1024)
        isTrue(big.shouldReport(256 * 1024))
        isFalse(big.shouldReport(512 * 1024 - 1))
    }),
]

@main
enum DownloadRulesTests {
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
