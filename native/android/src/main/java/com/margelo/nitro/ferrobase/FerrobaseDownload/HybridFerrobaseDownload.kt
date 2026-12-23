package com.margelo.nitro.ferrobase

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import androidx.annotation.Keep
import com.facebook.proguard.annotations.DoNotStrip
import com.margelo.nitro.NitroModules
import com.margelo.nitro.core.Promise
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.URI
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import okhttp3.Call
import okhttp3.CookieJar
import okhttp3.Headers
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request

// The Android code of FerrobaseDownload: a foreground download (GET) to a file below the cache or the files
// directory of the app. The rules (redirects, names, limits, progress) are in DownloadRules.kt.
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

    // The one executor of the module. Each download blocks one of its threads.
    private val executor = Executors.newCachedThreadPool { task ->
        Thread(task, "FerrobaseDownload").apply { isDaemon = true }
    }

    // All the fields below, and Job.call and Job.settled, are guarded by this lock.
    private val lock = Any()
    private val running = HashMap<Long, Job>()

    private class Job(val id: Long, val part: File, val promise: Promise<DownloadResult>) {
        var call: Call? = null

        // True when a cancel or the worker has settled the promise. Only the one that sets it settles.
        var settled = false
    }

    private class Fetched(val size: Long, val mimeType: String?, val finalUrl: String)

    override fun start(
        id: Double,
        request: DownloadRequest,
        onProgress: (received: Double, total: Double) -> Unit
    ): Promise<DownloadResult> =
        try {
            begin(id, request, onProgress)
        } catch (error: DownloadException) {
            Promise.rejected(error)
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
            throw DownloadException(DownloadErrorCode.Unsupported, "the URL is not valid")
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
        val job = Job(key, File(dir, DownloadRules.partFileName(request.fileName, key)), Promise())
        synchronized(lock) {
            if (running.containsKey(key)) {
                throw DownloadException(DownloadErrorCode.Busy, "the download id $key is in use")
            }
            running[key] = job
        }
        try {
            executor.execute { work(job, url, request, target, maxBytes, onProgress) }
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
        target: File,
        maxBytes: Long?,
        onProgress: (received: Double, total: Double) -> Unit
    ) {
        var claimed = false
        try {
            deleteStaleParts(job.part.parentFile!!)
            val fetched = fetch(job, Hop(first, request.headers.toList(), 0), maxBytes, onProgress)
            // Claim before the rename: after a cancel, no file that looks complete appears.
            claimed = claim(job)
            if (!claimed) {
                throw DownloadException(DownloadErrorCode.Aborted, "the download was cancelled")
            }
            moveIntoPlace(job.part, target, request.overwrite)
            job.promise.resolve(DownloadResult(target.absolutePath, fetched.size.toDouble(), fetched.mimeType, fetched.finalUrl))
        } catch (error: Throwable) {
            job.part.delete()
            if (claimed || claim(job)) {
                job.promise.reject(downloadError(error))
            }
        } finally {
            synchronized(lock) { running.remove(job.id) }
        }
    }

    private fun fetch(
        job: Job,
        first: Hop<Header>,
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
                    val total = body.contentLength()
                    DownloadRules.checkContentLength(total, maxBytes, job.part.parentFile!!.usableSpace)
                    val size = copy(job, body.byteStream(), total, maxBytes, onProgress)
                    val type = body.contentType()?.let { "${it.type}/${it.subtype}" }
                    return Fetched(size, type, response.request.url.toString())
                }
                hop = next
            }
        }
    }

    private fun requestOf(hop: Hop<Header>): Request {
        val url = hop.url.toString().toHttpUrlOrNull()
            ?: throw DownloadException(DownloadErrorCode.Network, "the URL of the redirect is not valid")
        val builder = Request.Builder().url(url).get()
        for (header in hop.headers) {
            builder.addHeader(header.name, header.value)
        }
        return builder.build()
    }

    // Writes the body to the part file (mode 0600) in blocks of 64 KiB, with the maxBytes check before each write.
    private fun copy(
        job: Job,
        input: InputStream,
        total: Long,
        maxBytes: Long?,
        onProgress: (received: Double, total: Double) -> Unit
    ): Long {
        val gate = ProgressGate(total)
        var received = 0L
        input.use { stream ->
            if (!job.part.createNewFile()) {
                throw DownloadException(DownloadErrorCode.Network, "the part file ${job.part.name} exists")
            }
            Os.chmod(job.part.path, PART_MODE)
            FileOutputStream(job.part).use { out ->
                val buffer = ByteArray(DownloadRules.COPY_BLOCK_BYTES)
                while (true) {
                    val count = stream.read(buffer)
                    if (count < 0) {
                        break
                    }
                    DownloadRules.checkReceived(received + count, maxBytes)
                    out.write(buffer, 0, count)
                    received += count
                    if (gate.shouldReport(received)) {
                        report(job, onProgress, received, total)
                    }
                }
                out.fd.sync()
            }
        }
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

    // A part file that no running download owns is left by a cancel, an error or a stop of the process. The check
    // and the delete are under the lock: a download registers (start) before its worker makes its part file.
    private fun deleteStaleParts(dir: File) {
        val names = dir.list() ?: return
        for (name in names.filter(DownloadRules::isPartFileName)) {
            val file = File(dir, name)
            synchronized(lock) {
                if (running.values.none { it.part == file }) {
                    file.delete()
                }
            }
        }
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
            throw error
        }
    }

    private fun checkHeaders(headers: Array<Header>) {
        try {
            val builder = Headers.Builder()
            for (header in headers) {
                builder.add(header.name, header.value)
            }
        } catch (error: IllegalArgumentException) {
            throw DownloadException(DownloadErrorCode.Unsupported, "a header is not valid: ${error.message}")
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
            throw DownloadException(DownloadErrorCode.Unsupported, "the directory ${path.name} cannot be made")
        }
        return path
    }

    private fun exists(file: File): Boolean =
        try {
            Os.lstat(file.path)
            true
        } catch (error: ErrnoException) {
            if (error.errno != OsConstants.ENOENT) {
                throw DownloadException(DownloadErrorCode.Unsupported, "${file.name} cannot be read: ${error.message}")
            }
            false
        }

    // There is no code for a local file error other than a full disk, so such an error is a Network error with the
    // text of the cause.
    private fun downloadError(error: Throwable): DownloadException {
        if (error is DownloadException) {
            return error
        }
        val full = generateSequence(error) { it.cause }.any {
            it is ErrnoException && (it.errno == OsConstants.ENOSPC || it.errno == OsConstants.EDQUOT)
        }
        if (full) {
            return DownloadException(DownloadErrorCode.NoSpace, "the disk is full", error)
        }
        val text = error.message ?: error.javaClass.simpleName
        return DownloadException(DownloadErrorCode.Network, text, error)
    }

    private companion object {
        // 0600: the owner reads and writes.
        const val PART_MODE = 384
    }
}
