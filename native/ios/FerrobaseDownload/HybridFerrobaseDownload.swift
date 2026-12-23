import Foundation
import NitroModules

private typealias Hop = DownloadRules.Hop
private typealias ProgressGate = DownloadRules.ProgressGate

// The iOS code of FerrobaseDownload: a foreground download (GET) to a file below the caches or the documents
// directory of the app. The rules (redirects, names, limits, progress, the sweep) are in DownloadRules.swift; the
// Android code (HybridFerrobaseDownload.kt) has the same behaviour.
class HybridFerrobaseDownload: HybridFerrobaseDownloadSpec {
    var apiVersion: Double { 1 }

    private let core: DownloadCore
    private let session: URLSession

    override init() {
        let queue = DispatchQueue(label: "FerrobaseDownload")
        let delegateQueue = OperationQueue()
        delegateQueue.maxConcurrentOperationCount = 1
        delegateQueue.underlyingQueue = queue
        core = DownloadCore(queue: queue)
        session = URLSession(configuration: Self.configuration(), delegate: core, delegateQueue: delegateQueue)
        super.init()
    }

    // The session holds its delegate (core) until it is invalidated, so the invalidation breaks that cycle. It is
    // done on the queue: a download that starts on the queue sees `closed` and does not make a task in a dead
    // session. Each running task ends with a cancel, and its promise rejects with Aborted.
    deinit {
        let core = core
        let session = session
        core.queue.async {
            core.closed = true
            session.invalidateAndCancel()
        }
    }

    // No cookies (S2), no cache, no stored credentials. Ruling N7: 60 s with no byte, no limit on the whole download.
    // URLSession has no own connect timeout: timeoutIntervalForRequest also limits the connect.
    private static func configuration() -> URLSessionConfiguration {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.httpCookieAcceptPolicy = .never
        configuration.urlCache = nil
        configuration.urlCredentialStorage = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = DownloadCore.idleTimeout
        configuration.timeoutIntervalForResource = TimeInterval(Int32.max)
        return configuration
    }

    // Nothing is thrown to JS: each failure is a rejected promise.
    func start(
        id: Double,
        request: DownloadRequest,
        onProgress: @escaping (_ received: Double, _ total: Double) -> Void
    ) throws -> Promise<DownloadResult> {
        do {
            return try core.begin(id: id, request: request, onProgress: onProgress, session: session)
        } catch {
            return Promise.rejected(withError: DownloadCore.jsError(DownloadCore.downloadError(error)))
        }
    }

    func cancel(id: Double) throws {
        core.cancel(id: id)
    }
}

// The state and the session delegate of one module instance. The module owns it; it has no reference to the module.
// Threads: `running`, Job.settled and Job.task are guarded by `lock`. All other state (`closed`, `byTask` and the
// other fields of Job) is used only on `queue`, the serial queue of the delegate. The part files are not in this
// state: each one has a unique name and a file lock, so a second instance (after a JS reload) never deletes a live
// one.
private final class DownloadCore: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    static let idleTimeout: TimeInterval = 60

    let queue: DispatchQueue
    var closed = false

    private let lock = NSLock()
    private var running: [Int64: Job] = [:]
    private var byTask: [Int: Job] = [:]

    init(queue: DispatchQueue) {
        self.queue = queue
    }

    // Sendable by the rule above: the lock guards some fields, the queue the rest.
    private final class Job: @unchecked Sendable {
        let id: Int64
        let promise = Promise<DownloadResult>()
        let dir: String
        let fileName: String
        let target: String
        let overwrite: Bool
        let maxBytes: Int64?
        let onProgress: (_ received: Double, _ total: Double) -> Void

        // Guarded by lock. True when a cancel or the end of the download has settled the promise. Only the one
        // that sets it settles.
        var settled = false
        var task: URLSessionDataTask?

        // Used only on the queue.
        var hop: Hop<Header>
        var part: PartFile?
        var failure: DownloadError?
        var received: Int64 = 0
        var total: Int64 = -1
        var gate = ProgressGate(total: -1)
        var mimeType: String?
        var finalUrl: String

        init(
            id: Int64, first: Hop<Header>, dir: String, fileName: String, overwrite: Bool, maxBytes: Int64?,
            onProgress: @escaping (_ received: Double, _ total: Double) -> Void
        ) {
            self.id = id
            hop = first
            self.dir = dir
            self.fileName = fileName
            // The name rule allows no separator, so the target is directly below dir (S3).
            target = dir + "/" + fileName
            self.overwrite = overwrite
            self.maxBytes = maxBytes
            self.onProgress = onProgress
            finalUrl = first.url.absoluteString
        }
    }

    private func locked<T>(_ body: () throws -> T) rethrows -> T {
        lock.lock()
        defer { lock.unlock() }
        return try body()
    }

    // Checks the request on the calling thread, registers the download and gives it to the queue.
    func begin(
        id: Double,
        request: DownloadRequest,
        onProgress: @escaping (_ received: Double, _ total: Double) -> Void,
        session: URLSession
    ) throws -> Promise<DownloadResult> {
        let key = try DownloadRules.idOf(id)
        let url = try DownloadRules.firstUrl(request.url)
        let headers = request.headers
        for header in headers {
            try DownloadRules.checkHeader(name: header.name, value: header.value)
        }
        let fileName = request.fileName
        try DownloadRules.checkFileName(fileName)
        let maxBytes = try DownloadRules.maxBytesOf(request.maxBytes)
        let dir = try Self.directoryOf(request.dir)
        let job = Job(
            id: key, first: Hop(url: url, headers: headers, redirects: 0), dir: dir, fileName: fileName,
            overwrite: request.overwrite, maxBytes: maxBytes, onProgress: onProgress
        )
        if !request.overwrite, try Self.exists(job.target) {
            throw DownloadError(.exists, "\(fileName) exists")
        }
        try locked {
            if running[key] != nil {
                throw DownloadError(.busy, "the download id \(key) is in use")
            }
            running[key] = job
        }
        queue.async { self.run(job, session: session) }
        return job.promise
    }

    func cancel(id: Double) {
        guard let key = try? DownloadRules.idOf(id) else {
            return
        }
        let found: (job: Job, task: URLSessionDataTask?)? = locked {
            guard let job = running[key], !job.settled else {
                return nil
            }
            job.settled = true
            return (job, job.task)
        }
        guard let found else {
            return
        }
        // The delegate sees the cancelled task, deletes the part file and does not settle again.
        found.task?.cancel()
        found.job.promise.reject(withError: Self.jsError(DownloadError(.aborted, "the download was cancelled")))
    }

    // On the queue: sweeps the dir, makes the part file and starts the first request.
    private func run(_ job: Job, session: URLSession) {
        do {
            if closed {
                throw DownloadError(.aborted, "the download was cancelled")
            }
            Self.sweep(job.dir)
            job.part = try Self.openPart(dir: job.dir, fileName: job.fileName)
            let request = Self.requestOf(job.hop)
            // The task is made under the lock, so a cancel either sees it or comes before it.
            let task: URLSessionDataTask? = locked {
                if job.settled {
                    return nil
                }
                let task = session.dataTask(with: request)
                job.task = task
                return task
            }
            guard let task else {
                throw DownloadError(.aborted, "the download was cancelled")
            }
            byTask[task.taskIdentifier] = job
            task.resume()
        } catch {
            finish(job, failure: Self.downloadError(error))
        }
    }

    // MARK: URLSessionDataDelegate (on the queue)

    // Our rule (S1), not the platform's: at most 10 redirects, https to http refused, and a new origin drops all
    // caller headers. The new request is our own; the request that URLSession proposes is not used.
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        guard let job = byTask[task.taskIdentifier], job.failure == nil else {
            task.cancel()
            completionHandler(nil)
            return
        }
        do {
            let location = response.value(forHTTPHeaderField: "Location")
            guard let next = try DownloadRules.nextHop(job.hop, status: response.statusCode, location: location) else {
                // Not a redirect by our rule: this answer is the final one, and its status is checked.
                completionHandler(nil)
                return
            }
            job.hop = next
            completionHandler(Self.requestOf(next))
        } catch {
            job.failure = Self.downloadError(error)
            task.cancel()
            completionHandler(nil)
        }
    }

    func urlSession(
        _ session: URLSession,
        dataTask: URLSessionDataTask,
        didReceive response: URLResponse,
        completionHandler: @escaping @Sendable (URLSession.ResponseDisposition) -> Void
    ) {
        guard let job = byTask[dataTask.taskIdentifier], job.failure == nil else {
            completionHandler(.cancel)
            return
        }
        do {
            guard let http = response as? HTTPURLResponse else {
                throw DownloadError(.network, "the answer is not HTTP")
            }
            // A backstop of S1: when URLSession followed a redirect to another origin without our rule, fail.
            if let url = http.url, !DownloadRules.sameOrigin(url, job.hop.url) {
                throw DownloadError(.network, "the answer came from an origin that our redirect rule did not give")
            }
            let location = http.value(forHTTPHeaderField: "Location")
            if try DownloadRules.nextHop(job.hop, status: http.statusCode, location: location) != nil {
                // A redirect that URLSession did not give to willPerformHTTPRedirection. Fail closed.
                throw DownloadError(.network, "the redirect (\(http.statusCode)) was not followed")
            }
            try DownloadRules.checkStatus(http.statusCode)
            // URLSession decodes gzip and deflate itself (and br, which our rule refuses, as Android does). The
            // response keeps the Content-Encoding header. expectedContentLength is -1 (NSURLResponseUnknownLength)
            // when the server gives no length. value(forHTTPHeaderField:) joins several lines with ", ", as the
            // Kotlin rule does.
            let coding = try DownloadRules.contentCodingOf(http.value(forHTTPHeaderField: "Content-Encoding"))
            let total = DownloadRules.expectedTotal(response.expectedContentLength, coding: coding)
            try DownloadRules.checkContentLength(total, maxBytes: job.maxBytes, freeSpace: { try Self.freeSpace(job.dir) })
            job.total = total
            job.gate = ProgressGate(total: total)
            job.mimeType = DownloadRules.mimeTypeOf(http.value(forHTTPHeaderField: "Content-Type"))
            job.finalUrl = (http.url ?? job.hop.url).absoluteString
            completionHandler(.allow)
        } catch {
            job.failure = Self.downloadError(error)
            completionHandler(.cancel)
        }
    }

    // Writes each block, with the maxBytes check before it.
    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        guard let job = byTask[dataTask.taskIdentifier], job.failure == nil, let part = job.part else {
            return
        }
        do {
            let received = job.received + Int64(data.count)
            try DownloadRules.checkReceived(received, maxBytes: job.maxBytes)
            try part.write(data)
            job.received = received
            if job.gate.shouldReport(received) {
                report(job)
            }
        } catch {
            job.failure = Self.downloadError(error)
            dataTask.cancel()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let job = byTask.removeValue(forKey: task.taskIdentifier) else {
            return
        }
        if let failure = job.failure {
            finish(job, failure: failure)
        } else if let error {
            finish(job, failure: Self.transferError(error))
        } else {
            finish(job, failure: nil)
        }
    }

    // MARK: The end of a download (on the queue)

    // The one end of each download. With no failure: sync, claim, rename, resolve. With a failure, or a claim that a
    // cancel won: delete the part file, then close it, so the path is this download's file until the delete.
    private func finish(_ job: Job, failure: DownloadError?) {
        var failure = failure
        var claimed = false
        if failure == nil {
            do {
                guard let part = job.part else {
                    throw DownloadError(.io, "the download has no part file")
                }
                try part.sync()
                report(job)
                // Claim before the rename: after a cancel, no file that looks complete appears.
                claimed = claim(job)
                if !claimed {
                    throw DownloadError(.aborted, "the download was cancelled")
                }
                // The rename is done while the lock is held, so a sweep never finds this part file unlocked.
                try Self.moveIntoPlace(part.path, job.target, overwrite: job.overwrite)
                // The bytes are synced and renamed: a close error changes nothing.
                part.close()
                let result = DownloadResult(
                    path: job.target, size: Double(job.received), mimeType: job.mimeType, finalUrl: job.finalUrl
                )
                job.promise.resolve(withResult: result)
            } catch {
                failure = Self.downloadError(error)
            }
        }
        if let failure {
            job.part?.delete()
            job.part?.close()
            if claimed || claim(job) {
                job.promise.reject(withError: Self.jsError(failure))
            }
        }
        locked { running[job.id] = nil }
    }

    private func claim(_ job: Job) -> Bool {
        locked {
            if job.settled {
                return false
            }
            job.settled = true
            return true
        }
    }

    // onProgress can still run just after a cancel; the JS layer ignores such a call.
    private func report(_ job: Job) {
        if !locked({ job.settled }) {
            job.onProgress(Double(job.received), Double(job.total))
        }
    }

    // MARK: Requests

    private static func requestOf(_ hop: Hop<Header>) -> URLRequest {
        var request = URLRequest(url: hop.url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: idleTimeout)
        request.httpMethod = "GET"
        request.httpShouldHandleCookies = false
        for header in hop.headers {
            request.addValue(header.value, forHTTPHeaderField: header.name)
        }
        // This header asks the server to send the body with no content coding. When a server codes it anyway,
        // URLSession decodes it (see contentCodingOf), so the file holds the decoded body, as on Android.
        if DownloadRules.needsIdentityEncoding(hop.headers.map { $0.name }) {
            request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        }
        return request
    }

    // MARK: Files

    private static func directoryOf(_ dir: DownloadDir) throws -> String {
        let kind: FileManager.SearchPathDirectory
        switch dir {
        case .cache:
            kind = .cachesDirectory
        case .documents:
            kind = .documentDirectory
        }
        guard let url = FileManager.default.urls(for: kind, in: .userDomainMask).first else {
            throw DownloadError(.unsupported, "the app has no \(dir.stringValue) directory")
        }
        do {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        } catch {
            throw fileError("make the \(dir.stringValue) directory", error)
        }
        return url.path
    }

    private static func exists(_ path: String) throws -> Bool {
        var info = stat()
        if lstat(path, &info) == 0 {
            return true
        }
        let code = errno
        if code != ENOENT {
            throw posixError("lstat \(lastComponent(path))", code)
        }
        return false
    }

    private static func freeSpace(_ dir: String) throws -> Int64 {
        let values: URLResourceValues
        do {
            values = try URL(fileURLWithPath: dir).resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
        } catch {
            throw fileError("read the free space", error)
        }
        guard let free = values.volumeAvailableCapacityForImportantUsage else {
            throw DownloadError(.io, "the free space of the disk is not known")
        }
        return free
    }

    // Makes a part file with a new random name: O_CREAT | O_EXCL | O_NOFOLLOW, mode 0600, and writes through that
    // descriptor. Then it takes the exclusive lock. A sweep can take the lock and delete the file in the gap between
    // the open and the lock; then the lock fails or the path is no longer this file, and it tries again with a new
    // name.
    private static func openPart(dir: String, fileName: String) throws -> PartFile {
        var random = SystemRandomNumberGenerator()
        for _ in 0..<partTries {
            let bytes = (0..<DownloadRules.partTokenBytes).map { _ in UInt8.random(in: .min ... .max, using: &random) }
            guard let token = DownloadRules.partToken(bytes) else {
                throw DownloadError(.io, "a part token could not be made")
            }
            let path = dir + "/" + DownloadRules.partFileName(fileName, token: token)
            let fd = open(path, O_CREAT | O_EXCL | O_WRONLY | O_NOFOLLOW | O_CLOEXEC, partMode)
            if fd < 0 {
                throw posixError("create \(lastComponent(path))", errno)
            }
            let part = PartFile(path: path, fd: fd)
            if flock(fd, LOCK_EX | LOCK_NB) != 0 {
                let code = errno
                if code == EWOULDBLOCK {
                    // A sweep holds the lock and deletes the file.
                    part.close()
                    continue
                }
                part.delete()
                part.close()
                throw posixError("lock \(lastComponent(path))", code)
            }
            if isSameFile(path, fd) {
                return part
            }
            part.close()
        }
        throw DownloadError(.io, "a part file could not be made in \(lastComponent(dir))")
    }

    // Deletes the part files of this dir that no download holds (DownloadRules.sweepStaleParts): one left by an
    // error or a stop of the process. A killed process releases its locks. A flock lock belongs to an open file, so
    // the probe of a part file of another instance of this process fails too.
    private static func sweep(_ dir: String) {
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: dir) else {
            return
        }
        DownloadRules.sweepStaleParts(
            names,
            tryLock: { name in probe(dir + "/" + name) },
            delete: { name in _ = unlink(dir + "/" + name) },
            release: { fd in _ = close(fd) }
        )
    }

    // The descriptor of the part file with its exclusive lock, or nil when another open file holds the lock or the
    // file has gone. O_NONBLOCK: the open of a FIFO with this name does not wait.
    private static func probe(_ path: String) -> Int32? {
        let fd = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        if fd < 0 {
            return nil
        }
        if flock(fd, LOCK_EX | LOCK_NB) != 0 {
            _ = close(fd)
            return nil
        }
        return fd
    }

    private static func isSameFile(_ path: String, _ fd: Int32) -> Bool {
        var byPath = stat()
        var byDescriptor = stat()
        guard lstat(path, &byPath) == 0, fstat(fd, &byDescriptor) == 0 else {
            return false
        }
        return byPath.st_dev == byDescriptor.st_dev && byPath.st_ino == byDescriptor.st_ino
    }

    // rename(2) replaces the target in one step. Without overwrite, renamex_np with RENAME_EXCL fails when the target
    // exists, in the same step, so there is no gap between a check and the rename.
    private static func moveIntoPlace(_ part: String, _ target: String, overwrite: Bool) throws {
        let result = overwrite ? rename(part, target) : renamex_np(part, target, UInt32(RENAME_EXCL))
        if result == 0 {
            return
        }
        let code = errno
        switch code {
        case EEXIST:
            throw DownloadError(.exists, "\(lastComponent(target)) exists")
        case EISDIR, ENOTEMPTY:
            throw DownloadError(.exists, "\(lastComponent(target)) is a directory")
        default:
            throw posixError("rename \(lastComponent(part))", code)
        }
    }

    // MARK: Errors

    // A URLSession error that our code did not cause: a cancel (the release of the module) is Aborted, the rest is
    // Network. URLSession itself refuses a redirect to a file: URL (-1102) with no call to
    // willPerformHTTPRedirection and no response, so that is Network here, where Android gives InsecureRedirect.
    private static func transferError(_ error: Error) -> DownloadError {
        guard let error = error as? URLError else {
            return DownloadError(.network, error.localizedDescription)
        }
        if error.code == .cancelled {
            return DownloadError(.aborted, "the download was cancelled")
        }
        return DownloadError(.network, "\(error.code.rawValue) \(error.localizedDescription)")
    }

    static func downloadError(_ error: Error) -> DownloadError {
        error as? DownloadError ?? fileError("an unexpected error", error)
    }

    static func jsError(_ error: DownloadError) -> Error {
        RuntimeError.error(withMessage: error.message)
    }

    private static func posixError(_ what: String, _ code: Int32) -> DownloadError {
        if code == ENOSPC || code == EDQUOT {
            return DownloadError(.noSpace, "the disk is full (\(what))")
        }
        return DownloadError(.io, "\(what): \(String(cString: strerror(code)))")
    }

    // A local file error: NoSpace for a full disk, else Io. FileHandle gives a Cocoa error with the POSIX error below
    // it.
    static func fileError(_ what: String, _ error: Error) -> DownloadError {
        if let error = error as? DownloadError {
            return error
        }
        var next: NSError? = error as NSError
        while let current = next {
            let posixFull = current.domain == NSPOSIXErrorDomain
                && (current.code == Int(ENOSPC) || current.code == Int(EDQUOT))
            let cocoaFull = current.domain == NSCocoaErrorDomain && current.code == NSFileWriteOutOfSpaceError
            if posixFull || cocoaFull {
                return DownloadError(.noSpace, "the disk is full (\(what))")
            }
            next = current.userInfo[NSUnderlyingErrorKey] as? NSError
        }
        return DownloadError(.io, "\(what): \(error.localizedDescription)")
    }

    static func lastComponent(_ path: String) -> String {
        (path as NSString).lastPathComponent
    }

    // 0600: the owner reads and writes.
    private static let partMode: mode_t = 0o600
    private static let partTries = 3
}

// An open part file with the exclusive lock of its download. close releases the lock; a second close does nothing.
private final class PartFile {
    let path: String
    private let fd: Int32
    private let handle: FileHandle
    private var closed = false

    init(path: String, fd: Int32) {
        self.path = path
        self.fd = fd
        handle = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
    }

    deinit {
        close()
    }

    func write(_ data: Data) throws {
        do {
            try handle.write(contentsOf: data)
        } catch {
            throw DownloadCore.fileError("write \(DownloadCore.lastComponent(path))", error)
        }
    }

    func sync() throws {
        if fsync(fd) != 0 {
            let error = NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
            throw DownloadCore.fileError("sync \(DownloadCore.lastComponent(path))", error)
        }
    }

    func delete() {
        _ = unlink(path)
    }

    func close() {
        if closed {
            return
        }
        closed = true
        _ = Darwin.close(fd)
    }
}
