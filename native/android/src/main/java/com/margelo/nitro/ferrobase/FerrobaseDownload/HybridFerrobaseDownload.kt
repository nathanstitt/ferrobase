package com.margelo.nitro.ferrobase

import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import androidx.annotation.Keep
import com.facebook.proguard.annotations.DoNotStrip
import com.margelo.nitro.NitroModules
import com.margelo.nitro.core.Promise
import com.margelo.nitro.ferrobase.DownloadRules.Hop
import com.margelo.nitro.ferrobase.DownloadRules.ProgressGate
import java.io.Closeable
import java.io.File
import java.io.FileDescriptor
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.URI
import java.security.SecureRandom
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.zip.Inflater
import okhttp3.Call
import okhttp3.CookieJar
import okhttp3.Headers
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import okio.BufferedSource
import okio.GzipSource
import okio.InflaterSource
import okio.buffer

// The Android code of FerrobaseDownload: a foreground download (GET) to a file below the cache or the files
// directory of the app. The rules (redirects, names, limits, progress, the sweep) are in DownloadRules.kt.
// Only JNI finds this class (by its name), so R8 must keep it.
@Keep
@DoNotStrip
class HybridFerrobaseDownload : HybridFerrobaseDownloadSpec() {
    override val apiVersion: Double = 1.0

    // Owner ruling O2: a fresh builder, not OkHttpClientProvider. The system trust and the network security config of
    // the app apply; the OkHttpClientFactory of the app (interceptors, certificate pinning) does not. Our code
    // follows the redirects (DownloadRules.nextHop). No cookies (S2). Ruling N7: connect 30 s, read 60 s with no
    // byte, no limit on the whole download.
    private val client: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .followRedirects(false)
            .followSslRedirects(false)
            .cookieJar(CookieJar.NO_COOKIES)
            .connectTimeout(30, TimeUnit.SECONDS)
            .readTimeout(60, TimeUnit.SECONDS)
            .callTimeout(0, TimeUnit.SECONDS)
            .build()
    }

    // The one executor of this instance. Each download blocks one of its threads.
    private val executor = Executors.newCachedThreadPool { task ->
        Thread(task, "FerrobaseDownload").apply { isDaemon = true }
    }

    private val random = SecureRandom()

    // The ids of this instance, for cancel. `running`, Job.call and Job.settled are guarded by this lock. The part
    // files are not in this state: each one has a unique name and a file lock (see openPart and sweep), so a second
    // instance (after a JS reload) or a second process never deletes a live one.
    private val lock = Any()
    private val running = HashMap<Long, Job>()

    private class Job(val id: Long, val promise: Promise<DownloadResult>) {
        var call: Call? = null

        // True when a cancel or the worker has settled the promise. Only the one that sets it settles.
        var settled = false
    }

    // An open part file, with the exclusive lock of this download. Close releases the lock.
    private class PartFile(val file: File, val out: FileOutputStream) : Closeable {
        override fun close() = out.close()
    }

    private class Fetched(val size: Long, val mimeType: String?, val finalUrl: String)

    // Nothing is thrown to JS: each failure is a rejected promise.
    override fun start(
        id: Double,
        request: DownloadRequest,
        onProgress: (received: Double, total: Double) -> Unit
    ): Promise<DownloadResult> =
        try {
            begin(id, request, onProgress)
        } catch (error: Throwable) {
            Promise.rejected(downloadError(error))
        }

    // Checks the request on the calling thread, registers the download and gives it to the executor.
    private fun begin(
        id: Double,
        request: DownloadRequest,
        onProgress: (received: Double, total: Double) -> Unit
    ): Promise<DownloadResult> {
        val key = DownloadRules.idOf(id)
        val url = DownloadRules.firstUrl(request.url)
        if (url.toString().toHttpUrlOrNull() == null) {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "the URL is not valid")
        }
        checkHeaders(request.headers)
        DownloadRules.checkFileName(request.fileName)
        val maxBytes = DownloadRules.maxBytesOf(request.maxBytes)
        val dir = directoryOf(request.dir)
        // The name rule allows no separator, so the target is directly below dir (S3).
        val target = File(dir, request.fileName)
        if (!request.overwrite && exists(target)) {
            throw DownloadException(DownloadErrorCode.Exists, "${request.fileName} exists")
        }
        val job = Job(key, Promise())
        synchronized(lock) {
            if (running.containsKey(key)) {
                throw DownloadException(DownloadErrorCode.Busy, "the download id $key is in use")
            }
            running[key] = job
        }
        try {
            executor.execute { work(job, url, request, dir, target, maxBytes, onProgress) }
        } catch (error: RuntimeException) {
            synchronized(lock) { running.remove(key) }
            throw DownloadException(DownloadErrorCode.Unsupported, "the download could not start: ${error.message}")
        }
        return job.promise
    }

    override fun cancel(id: Double) {
        val key = try {
            DownloadRules.idOf(id)
        } catch (error: DownloadException) {
            return
        }
        val job = synchronized(lock) {
            val job = running[key]
            if (job == null || job.settled) {
                return
            }
            job.settled = true
            job.call?.cancel()
            job
        }
        // The worker sees the cancelled call, deletes the part file and does not settle again.
        job.promise.reject(DownloadException(DownloadErrorCode.Aborted, "the download was cancelled"))
    }

    // The worker of one download, on the executor.
    private fun work(
        job: Job,
        first: URI,
        request: DownloadRequest,
        dir: File,
        target: File,
        maxBytes: Long?,
        onProgress: (received: Double, total: Double) -> Unit
    ) {
        var claimed = false
        var part: PartFile? = null
        try {
            sweep(dir)
            part = openPart(dir, request.fileName)
            val fetched = fetch(job, Hop(first, request.headers.toList(), 0), part, maxBytes, onProgress)
            // Claim before the rename: after a cancel, no file that looks complete appears.
            claimed = claim(job)
            if (!claimed) {
                throw DownloadException(DownloadErrorCode.Aborted, "the download was cancelled")
            }
            // The rename is done while the lock is held, so a sweep never finds this part file unlocked.
            moveIntoPlace(part.file, target, request.overwrite)
            job.promise.resolve(DownloadResult(target.absolutePath, fetched.size.toDouble(), fetched.mimeType, fetched.finalUrl))
        } catch (error: Throwable) {
            // Delete before the close: while the lock is held, the path is still this download's file.
            part?.file?.delete()
            if (claimed || claim(job)) {
                job.promise.reject(downloadError(error))
            }
        } finally {
            try {
                part?.close()
            } catch (error: IOException) {
                // The bytes are already synced and renamed, or the file is deleted: a close error changes nothing.
            }
            synchronized(lock) { running.remove(job.id) }
        }
    }

    private fun fetch(
        job: Job,
        first: Hop<Header>,
        part: PartFile,
        maxBytes: Long?,
        onProgress: (received: Double, total: Double) -> Unit
    ): Fetched {
        var hop = first
        while (true) {
            val call = client.newCall(requestOf(hop))
            synchronized(lock) {
                if (job.settled) {
                    throw DownloadException(DownloadErrorCode.Aborted, "the download was cancelled")
                }
                job.call = call
            }
            call.execute().use { response ->
                val next = DownloadRules.nextHop(hop, response.code, response.header("Location"))
                if (next == null) {
                    DownloadRules.checkStatus(response.code)
                    val body = response.body
                        ?: throw DownloadException(DownloadErrorCode.Network, "the answer has no body")
                    val coding = DownloadRules.contentCodingOf(response.headers("Content-Encoding"))
                    val total = DownloadRules.expectedTotal(body.contentLength(), coding)
                    val dir = part.file.parentFile
                        ?: throw DownloadException(DownloadErrorCode.Io, "the part file has no directory")
                    DownloadRules.checkContentLength(total, maxBytes, dir.usableSpace)
                    val size = copy(job, decoded(body.source(), coding).inputStream(), part, total, maxBytes, onProgress)
                    val type = body.contentType()?.let { "${it.type}/${it.subtype}" }
                    return Fetched(size, type, response.request.url.toString())
                }
                hop = next
            }
        }
    }

    // The decoded body. OkHttp decodes nothing, because the request sets Accept-Encoding itself (requestOf). A decode
    // error is an IOException of the read, so a Network error. The close of the result closes the body and ends the
    // Inflater.
    private fun decoded(source: BufferedSource, coding: DownloadRules.ContentCoding): BufferedSource =
        when (coding) {
            DownloadRules.ContentCoding.Identity -> source
            DownloadRules.ContentCoding.Gzip -> GzipSource(source).buffer()
            // `deflate` is the zlib format (RFC 9110), so the Inflater is not in nowrap mode.
            DownloadRules.ContentCoding.Deflate -> InflaterSource(source, Inflater()).buffer()
        }

    private fun requestOf(hop: Hop<Header>): Request {
        val url = hop.url.toString().toHttpUrlOrNull()
            ?: throw DownloadException(DownloadErrorCode.Network, "the URL of the redirect is not valid")
        val builder = Request.Builder().url(url).get()
        for (header in hop.headers) {
            builder.addHeader(header.name, header.value)
        }
        if (DownloadRules.needsIdentityEncoding(hop.headers.map { it.name })) {
            builder.header("Accept-Encoding", "identity")
        }
        return builder.build()
    }

    // Writes the body in blocks of 64 KiB, with the maxBytes check before each write, then syncs the file.
    private fun copy(
        job: Job,
        input: InputStream,
        part: PartFile,
        total: Long,
        maxBytes: Long?,
        onProgress: (received: Double, total: Double) -> Unit
    ): Long {
        val gate = ProgressGate(total)
        var received = 0L
        input.use { stream ->
            val buffer = ByteArray(DownloadRules.COPY_BLOCK_BYTES)
            while (true) {
                // A read error is a Network error; a write error is local (local).
                val count = stream.read(buffer)
                if (count < 0) {
                    break
                }
                DownloadRules.checkReceived(received + count, maxBytes)
                local("write ${part.file.name}") { part.out.write(buffer, 0, count) }
                received += count
                if (gate.shouldReport(received)) {
                    report(job, onProgress, received, total)
                }
            }
        }
        local("sync ${part.file.name}") { part.out.fd.sync() }
        report(job, onProgress, received, total)
        return received
    }

    private fun report(job: Job, onProgress: (received: Double, total: Double) -> Unit, received: Long, total: Long) {
        if (!synchronized(lock) { job.settled }) {
            onProgress(received.toDouble(), total.toDouble())
        }
    }

    private fun claim(job: Job): Boolean =
        synchronized(lock) {
            if (job.settled) {
                false
            } else {
                job.settled = true
                true
            }
        }

    // Makes a part file with a new random name: O_CREAT | O_EXCL | O_NOFOLLOW, mode 0600, and writes through that
    // descriptor (no second open by path, which would follow a link). Then it takes the exclusive lock. A sweep can
    // delete the file in the gap between the open and the lock; then the path is no longer this file, and it tries
    // again with a new name.
    private fun openPart(dir: File, fileName: String): PartFile {
        repeat(PART_TRIES) {
            val token = DownloadRules.partToken(ByteArray(DownloadRules.PART_TOKEN_BYTES).also(random::nextBytes))
            val file = File(dir, DownloadRules.partFileName(fileName, token))
            val flags = OsConstants.O_CREAT or OsConstants.O_EXCL or OsConstants.O_WRONLY or OsConstants.O_NOFOLLOW
            val out = local("create ${file.name}") { streamOf(Os.open(file.path, flags, PART_MODE)) }
            try {
                local("lock ${file.name}") { out.channel.lock() }
                if (isSameFile(file, out.fd)) {
                    return PartFile(file, out)
                }
                out.close()
            } catch (error: Throwable) {
                out.close()
                file.delete()
                throw error
            }
        }
        throw DownloadException(DownloadErrorCode.Io, "a part file could not be made in ${dir.name}")
    }

    // Deletes the part files of this dir that no download holds (DownloadRules.sweepStaleParts): one left by a
    // cancel, an error or a stop of the process. A killed process releases its locks.
    private fun sweep(dir: File) {
        val names = dir.list()?.toList() ?: return
        DownloadRules.sweepStaleParts(
            names,
            tryLock = { name -> probe(File(dir, name)) },
            delete = { name -> File(dir, name).delete() },
            release = { held ->
                try {
                    held.close()
                } catch (error: IOException) {
                    // The file is deleted, and the close releases the lock also when it fails.
                }
            },
        )
    }

    // The part file open with its exclusive lock, or null when another process holds the lock or the file has gone.
    // tryLock throws OverlappingFileLockException when another instance of this process holds it.
    private fun probe(file: File): FileOutputStream? {
        val out = try {
            streamOf(Os.open(file.path, OsConstants.O_WRONLY or OsConstants.O_NOFOLLOW, 0))
        } catch (error: ErrnoException) {
            return null
        }
        try {
            if (out.channel.tryLock() == null) {
                out.close()
                return null
            }
            return out
        } catch (error: Throwable) {
            out.close()
            throw error
        }
    }

    // A stream that owns its descriptor: a duplicate of fd in a ParcelFileDescriptor. fd itself is closed here.
    private fun streamOf(fd: FileDescriptor): FileOutputStream =
        try {
            ParcelFileDescriptor.AutoCloseOutputStream(ParcelFileDescriptor.dup(fd))
        } finally {
            try {
                Os.close(fd)
            } catch (error: ErrnoException) {
                // The duplicate holds the file; a failed close of the first descriptor leaks nothing more.
            }
        }

    private fun isSameFile(file: File, fd: FileDescriptor): Boolean =
        try {
            val byPath = Os.lstat(file.path)
            val open = Os.fstat(fd)
            byPath.st_dev == open.st_dev && byPath.st_ino == open.st_ino
        } catch (error: ErrnoException) {
            false
        }

    // rename(2) replaces the target in one step. Without overwrite, the target is checked again just before it. Only
    // the app can make a file in its own directories, so the gap between the check and the rename is the app's own.
    // link(2) would close the gap, but Android can refuse a hard link to an app.
    private fun moveIntoPlace(part: File, target: File, overwrite: Boolean) {
        if (!overwrite && exists(target)) {
            throw DownloadException(DownloadErrorCode.Exists, "${target.name} exists")
        }
        try {
            Os.rename(part.path, target.path)
        } catch (error: ErrnoException) {
            if (error.errno == OsConstants.EISDIR || error.errno == OsConstants.ENOTEMPTY) {
                throw DownloadException(DownloadErrorCode.Exists, "${target.name} is a directory")
            }
            throw localError("rename ${part.name}", error)
        }
    }

    private fun checkHeaders(headers: Array<Header>) {
        try {
            val builder = Headers.Builder()
            for (header in headers) {
                builder.add(header.name, header.value)
            }
        } catch (error: IllegalArgumentException) {
            throw DownloadException(DownloadErrorCode.InvalidRequest, "a header is not valid: ${error.message}")
        }
    }

    private fun directoryOf(dir: DownloadDir): File {
        val context = NitroModules.applicationContext
            ?: throw DownloadException(DownloadErrorCode.Unsupported, "the React context is not ready")
        val path = when (dir) {
            DownloadDir.CACHE -> context.cacheDir
            DownloadDir.DOCUMENTS -> context.filesDir
        }
        if (!path.isDirectory && !path.mkdirs()) {
            throw DownloadException(DownloadErrorCode.Io, "the directory ${path.name} cannot be made")
        }
        return path
    }

    private fun exists(file: File): Boolean =
        try {
            Os.lstat(file.path)
            true
        } catch (error: ErrnoException) {
            if (error.errno != OsConstants.ENOENT) {
                throw localError("lstat ${file.name}", error)
            }
            false
        }

    // Runs a local file operation: its failure is Io (NoSpace for a full disk), not Network.
    private inline fun <T> local(what: String, block: () -> T): T =
        try {
            block()
        } catch (error: IOException) {
            throw localError(what, error)
        } catch (error: ErrnoException) {
            throw localError(what, error)
        }

    private fun localError(what: String, error: Throwable): DownloadException {
        val full = generateSequence(error) { it.cause }.any {
            it is ErrnoException && (it.errno == OsConstants.ENOSPC || it.errno == OsConstants.EDQUOT)
        }
        if (full) {
            return DownloadException(DownloadErrorCode.NoSpace, "the disk is full ($what)", error)
        }
        return DownloadException(DownloadErrorCode.Io, "$what: ${error.message ?: error.javaClass.simpleName}", error)
    }

    // Local operations throw their own DownloadException (local), so an IOException that is left is from OkHttp.
    private fun downloadError(error: Throwable): DownloadException =
        when (error) {
            is DownloadException -> error
            is IOException -> DownloadException(DownloadErrorCode.Network, error.message ?: error.javaClass.simpleName, error)
            else -> localError("an unexpected error", error)
        }

    private companion object {
        // 0600: the owner reads and writes.
        const val PART_MODE = 384
        const val PART_TRIES = 3
    }
}
