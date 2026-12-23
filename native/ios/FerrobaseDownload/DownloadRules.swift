import Foundation

// The pure rules of FerrobaseDownload, as android/.../DownloadRules.kt: the same codes, redirects, names, part files,
// limits and progress. This file uses Foundation only (no UIKit, no Nitro type): ios/rules-test/run.sh compiles it
// with its tests.

// The codes of the reject messages (`<Code>: <text>`), as FilesError of @ferrobase/client/files.
enum DownloadErrorCode: String {
    case invalidName = "InvalidName"
    case invalidRequest = "InvalidRequest"
    case exists = "Exists"
    case tooLarge = "TooLarge"
    case noSpace = "NoSpace"
    case httpStatus = "HttpStatus"
    case tooManyRedirects = "TooManyRedirects"
    case insecureRedirect = "InsecureRedirect"
    case aborted = "Aborted"
    case busy = "Busy"
    case network = "Network"
    case io = "Io"
    case unsupported = "Unsupported"
}

struct DownloadError: Error, CustomStringConvertible {
    let code: DownloadErrorCode
    let text: String

    init(_ code: DownloadErrorCode, _ text: String) {
        self.code = code
        self.text = text
    }

    var message: String { "\(code.rawValue): \(text)" }
    var description: String { message }
}

// The pod has one Swift module for all the native modules, so the types of these rules are nested in DownloadRules:
// a later module cannot clash with them.
enum DownloadRules {
    // The content coding of an answer. The file holds the decoded body on both platforms.
    enum ContentCoding: Equatable {
        case identity
        case gzip
        case deflate
    }

    // The Content-Encoding value: absent, empty or `identity`, `gzip` or `deflate` (case ignored). Each other value
    // (also a list such as `gzip, deflate`) fails, so that no platform writes bytes that the other cannot decode.
    static func contentCodingOf(_ header: String?) throws -> ContentCoding {
        let value = header?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        switch value.lowercased() {
        case "", "identity":
            return .identity
        case "gzip":
            return .gzip
        case "deflate":
            return .deflate
        default:
            throw DownloadError(.network, "unsupported content encoding \(clip(value))")
        }
    }

    // The total for the checks before the first byte and for the progress. With a content coding, Content-Length
    // is the coded size, so the total is not known (-1).
    static func expectedTotal(_ contentLength: Int64, coding: ContentCoding) -> Int64 {
        coding == .identity ? contentLength : -1
    }

    struct Origin: Equatable {
        let scheme: String
        let host: String
        let port: Int
    }

    // One request of a download: its URL, the caller headers that it sends, and the count of redirects before it.
    struct Hop<H> {
        let url: URL
        let headers: [H]
        let redirects: Int
    }

    static let maxRedirects = 10
    static let maxNameBytes = 255
    static let maxErrorValue = 64

    // A value from the server, cut to at most maxErrorValue code points for an error text, as Kotlin.
    private static func clip(_ value: String) -> String {
        var kept = String.UnicodeScalarView()
        kept.append(contentsOf: value.unicodeScalars.prefix(maxErrorValue))
        return String(kept)
    }
    static let progressBytes: Int64 = 256 * 1024
    static let partTokenBytes = 16
    private static let partSuffix = ".ferrobase-part"
    private static let redirectStatuses: Set<Int> = [301, 302, 303, 307, 308]
    private static let maxSafeInteger = 9007199254740991.0

    static func originOf(_ url: URL) -> Origin {
        let parts = URLComponents(url: url, resolvingAgainstBaseURL: true)
        let scheme = (parts?.scheme ?? "").lowercased()
        let port = parts?.port ?? (scheme == "https" ? 443 : 80)
        return Origin(scheme: scheme, host: (parts?.host ?? "").lowercased(), port: port)
    }

    static func sameOrigin(_ a: URL, _ b: URL) -> Bool {
        originOf(a) == originOf(b)
    }

    // The URL that the caller gives: http or https, with a host. Other schemes (file:, content:, data:) fail.
    // URLComponents parses by RFC 3986, so a space or another bad character fails too.
    static func firstUrl(_ text: String) throws -> URL {
        guard let parts = URLComponents(string: text), let url = parts.url else {
            throw DownloadError(.invalidRequest, "the URL is not valid")
        }
        guard isHttp(parts.scheme) else {
            throw DownloadError(.invalidRequest, "only http and https URLs are supported")
        }
        guard let host = parts.host, !host.isEmpty else {
            throw DownloadError(.invalidRequest, "the URL has no host")
        }
        return url
    }

    // The next request after an answer with this status, or nil when the answer is not a redirect. A redirect to a
    // new origin drops all caller headers, and they stay dropped for the next redirects.
    static func nextHop<H>(_ current: Hop<H>, status: Int, location: String?) throws -> Hop<H>? {
        guard redirectStatuses.contains(status) else {
            return nil
        }
        guard current.redirects < maxRedirects else {
            throw DownloadError(.tooManyRedirects, "more than \(maxRedirects) redirects")
        }
        let raw = location?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !raw.isEmpty else {
            throw DownloadError(.network, "the redirect (\(status)) has no Location")
        }
        // RFC 3986 resolution: a base with no path resolves as if its path is `/`.
        guard URLComponents(string: raw) != nil,
            let resolved = URL(string: raw, relativeTo: current.url)?.absoluteURL,
            let parts = URLComponents(url: resolved, resolvingAgainstBaseURL: true)
        else {
            throw DownloadError(.network, "the Location of the redirect is not valid")
        }
        guard isHttp(parts.scheme) else {
            throw DownloadError(.insecureRedirect, "a redirect to a URL that is not http or https")
        }
        guard let host = parts.host, !host.isEmpty else {
            throw DownloadError(.network, "the Location of the redirect has no host")
        }
        if current.url.scheme?.lowercased() == "https" && parts.scheme?.lowercased() == "http" {
            throw DownloadError(.insecureRedirect, "a redirect from https to http")
        }
        let headers = sameOrigin(current.url, resolved) ? current.headers : []
        return Hop(url: resolved, headers: headers, redirects: current.redirects + 1)
    }

    // When the caller sends no Accept-Encoding, the request sends `Accept-Encoding: identity`, so that the server
    // sends the bytes with no content coding and Content-Length is valid.
    static func needsIdentityEncoding(_ names: [String]) -> Bool {
        !names.contains { $0.lowercased() == "accept-encoding" }
    }

    // The header rule of OkHttp (Headers.Builder), which Android uses: a name of 1 or more characters from U+0021 to
    // U+007E, and a value of tabs and characters from U+0020 to U+007E. So no CR or LF can split a header.
    static func checkHeader(name: String, value: String) throws {
        guard !name.isEmpty, name.unicodeScalars.allSatisfy({ (0x21...0x7E).contains($0.value) }) else {
            throw DownloadError(.invalidRequest, "a header is not valid: the name \(name.debugDescription)")
        }
        guard value.unicodeScalars.allSatisfy({ $0 == "\t" || (0x20...0x7E).contains($0.value) }) else {
            throw DownloadError(.invalidRequest, "a header is not valid: the value of \(name)")
        }
    }

    // `type/subtype` in lower case from a Content-Type value, or nil when it is absent or not valid. This is the rule
    // of OkHttp's MediaType (which Android uses): the type and the subtype are tokens, and each parameter is
    // `;`, then spaces, then an optional `token=token` or `token="text"`.
    static func mimeTypeOf(_ contentType: String?) -> String? {
        guard let text = contentType?.trimmingCharacters(in: .whitespaces), !text.isEmpty,
            let match = mediaType.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)),
            let type = Range(match.range(at: 1), in: text), let subtype = Range(match.range(at: 2), in: text)
        else {
            return nil
        }
        return "\(text[type].lowercased())/\(text[subtype].lowercased())"
    }

    private static let mediaType: NSRegularExpression = {
        let token = "[a-zA-Z0-9\\-!#$%&'*+.^_`{|}~]+"
        let parameter = ";[ \\t\\n\\x0B\\f\\r]*(?:\(token)=(?:\(token)|\"[^\"]*\"))?"
        // The pattern is a constant, so it always compiles.
        return try! NSRegularExpression(pattern: "^(\(token))/(\(token))(?:\(parameter))*$")
    }()

    // 1-255 bytes of UTF-8, not `.` or `..`, with no `/`, `\`, NUL or control character. A name that looks like a
    // part file fails too: a later start in that directory could delete it. A Swift String is always valid Unicode:
    // the Nitro bridge puts U+FFFD in place of a bad UTF-8 sequence.
    static func checkFileName(_ name: String) throws {
        if name == "." || name == ".." {
            throw DownloadError(.invalidName, "the file name cannot be . or ..")
        }
        if name.unicodeScalars.contains(where: { $0 == "/" || $0 == "\\" || isControl($0) }) {
            throw DownloadError(.invalidName, "the file name has a separator or a control character")
        }
        let bytes = name.utf8.count
        if bytes < 1 || bytes > maxNameBytes {
            throw DownloadError(.invalidName, "the file name is not 1-\(maxNameBytes) bytes of UTF-8")
        }
        if isPartFileName(name) {
            throw DownloadError(.invalidName, "the file name has the form of a part file")
        }
    }

    // The token of a part file: 128 random bits (the caller gives them) in lower-case hex, or nil for a wrong count.
    // Each start has its own, so two processes or two instances never share a part file.
    static func partToken(_ bytes: [UInt8]) -> String? {
        guard bytes.count == partTokenBytes else {
            return nil
        }
        return bytes.map { byte in
            let hex = String(byte, radix: 16)
            return byte < 0x10 ? "0" + hex : hex
        }.joined()
    }

    // `.<fileName>.<token>.ferrobase-part`. When that is more than 255 bytes, the file name in it is cut at a code
    // point. The token keeps it unique.
    static func partFileName(_ fileName: String, token: String) -> String {
        let suffix = ".\(token)\(partSuffix)"
        let room = maxNameBytes - 1 - suffix.utf8.count
        var kept = String.UnicodeScalarView()
        var used = 0
        for scalar in fileName.unicodeScalars {
            let size = String(scalar).utf8.count
            if used + size > room {
                break
            }
            kept.append(scalar)
            used += size
        }
        return "." + String(kept) + suffix
    }

    // As the regular expression `^\..+\.[0-9a-f]{32}\.ferrobase-part$` of Kotlin, on the UTF-8 bytes: the fixed
    // parts are ASCII, and `.+` is one or more of any byte.
    static func isPartFileName(_ name: String) -> Bool {
        let bytes = Array(name.utf8)
        let suffix = Array(partSuffix.utf8)
        let tail = 1 + 2 * partTokenBytes + suffix.count
        guard bytes.count >= 1 + 1 + tail, bytes[0] == UInt8(ascii: "."), bytes.suffix(suffix.count).elementsEqual(suffix)
        else {
            return false
        }
        let dot = bytes.count - tail
        let hex = bytes[(dot + 1)..<(bytes.count - suffix.count)]
        return bytes[dot] == UInt8(ascii: ".") && hex.allSatisfy(isLowerHex)
    }

    // Deletes each part file that no download holds. A running download holds an exclusive lock on its part file
    // until the rename. tryLock gives the lock, or nil when another open file (this process or another) holds it or
    // the file has gone; then the file stays. The lock is released after the delete, also when the delete fails.
    static func sweepStaleParts<L>(
        _ names: [String],
        tryLock: (String) -> L?,
        delete: (String) throws -> Void,
        release: (L) -> Void
    ) rethrows {
        for name in names where isPartFileName(name) {
            guard let lock = tryLock(name) else {
                continue
            }
            defer { release(lock) }
            try delete(name)
        }
    }

    // The id from JS: a whole number from 0 to 2^53 - 1.
    static func idOf(_ value: Double) throws -> Int64 {
        guard value.isFinite, value >= 0, value <= maxSafeInteger, value == value.rounded(.down) else {
            throw DownloadError(.invalidRequest, "the download id is not a whole number from 0 to 2^53 - 1")
        }
        return Int64(value)
    }

    // maxBytes from JS: absent (no limit) or a whole number that is not negative. A value past Int64.max gives
    // Int64.max, as toLong() in Kotlin.
    static func maxBytesOf(_ value: Double?) throws -> Int64? {
        guard let value else {
            return nil
        }
        guard value.isFinite, value >= 0, value == value.rounded(.down) else {
            throw DownloadError(.invalidRequest, "maxBytes is not a whole number that is 0 or more")
        }
        return value >= Double(Int64.max) ? Int64.max : Int64(value)
    }

    // Before the first byte. A length of -1 is not known. freeSpace is read only when the length is known.
    static func checkContentLength(_ length: Int64, maxBytes: Int64?, freeSpace: () throws -> Int64) throws {
        if length < 0 {
            return
        }
        if let maxBytes, length > maxBytes {
            throw DownloadError(.tooLarge, "the body is \(length) bytes, more than maxBytes \(maxBytes)")
        }
        let free = try freeSpace()
        if length > free {
            throw DownloadError(.noSpace, "the body is \(length) bytes, and the disk has \(free) bytes free")
        }
    }

    // While it writes.
    static func checkReceived(_ received: Int64, maxBytes: Int64?) throws {
        if let maxBytes, received > maxBytes {
            throw DownloadError(.tooLarge, "the body is more than maxBytes \(maxBytes)")
        }
    }

    static func checkStatus(_ status: Int) throws {
        if !(200...299).contains(status) {
            throw DownloadError(.httpStatus, "\(status) the server did not answer 2xx")
        }
    }

    private static func isHttp(_ scheme: String?) -> Bool {
        let scheme = scheme?.lowercased()
        return scheme == "http" || scheme == "https"
    }

    // As Character.isISOControl in Java: U+0000-U+001F and U+007F-U+009F.
    private static func isControl(_ scalar: Unicode.Scalar) -> Bool {
        scalar.value < 0x20 || (0x7F...0x9F).contains(scalar.value)
    }

    private static func isLowerHex(_ byte: UInt8) -> Bool {
        (UInt8(ascii: "0")...UInt8(ascii: "9")).contains(byte) || (UInt8(ascii: "a")...UInt8(ascii: "f")).contains(byte)
    }
}

extension DownloadRules {
    // Says when to call onProgress: at most once for each 256 KiB, or for each whole percent when the total is
    // known. The caller also calls onProgress once at the end.
    final class ProgressGate {
        private let total: Int64
        private var lastBytes: Int64 = 0
        private var lastPercent: Int64 = 0

        init(total: Int64) {
            self.total = total
        }

        func shouldReport(_ received: Int64) -> Bool {
            // A count past Int64.max / 100 cannot be multiplied; it is 100 percent (Kotlin wraps there).
            let (scaled, overflow) = received.multipliedReportingOverflow(by: 100)
            let percent = total > 0 ? (overflow ? 100 : scaled / total) : 0
            let byBytes = received - lastBytes >= DownloadRules.progressBytes
            let byPercent = total > 0 && percent > lastPercent
            if !byBytes && !byPercent {
                return false
            }
            lastBytes = received
            lastPercent = max(lastPercent, percent)
            return true
        }
    }
}
