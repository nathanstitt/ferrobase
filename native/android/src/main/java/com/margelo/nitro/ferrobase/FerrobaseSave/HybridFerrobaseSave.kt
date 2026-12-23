package com.margelo.nitro.ferrobase

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.annotation.Keep
import com.facebook.proguard.annotations.DoNotStrip
import com.facebook.react.bridge.ActivityEventListener
import com.facebook.react.bridge.LifecycleEventListener
import com.facebook.react.bridge.ReactApplicationContext
import com.facebook.react.bridge.UiThreadUtil
import com.margelo.nitro.NitroModules
import com.margelo.nitro.core.Promise
import com.margelo.nitro.ferrobase.SaveRules.ErrorCode
import com.margelo.nitro.ferrobase.SaveRules.SaveException
import java.io.File
import java.io.IOException
import java.util.concurrent.Executors

// The Android code of FerrobaseSave: the system save dialog (ACTION_CREATE_DOCUMENT) for one file below the cache or
// the files directory of the app, then a copy to the URI that the user selects. The rules (path, name, MIME type) are
// in SaveRules.kt. As One's HybridOneDocumentPicker.kt, it starts the intent from the current activity and reads the
// result through an ActivityEventListener: a hybrid object has no lifecycle owner for an activity result launcher.
// Only JNI finds this class (by its name), so R8 must keep it.
//
// Threads: save checks the request on the JS thread; the start of the dialog, onActivityResult and onHostDestroy
// run on the UI thread; the copy runs on
// `executor`. `open` and Dialog.copying are guarded by `lock`. A dialog settles its promise only after it takes
// itself out of `open` (take), so the promise settles once.
//
// Ruling (the activity stops while the dialog is open): onHostDestroy rejects the promise with Unsupported and
// removes the listeners. Then a later result of that dialog finds no open dialog with its request code and does
// nothing; onNewIntent always does nothing. After a result, the dialog is in its copy: then onHostDestroy does
// nothing, and the copy settles. Cost: when the activity stops and the user then selects a place, the provider has
// made an empty document there, which this code does not delete.
@Keep
@DoNotStrip
class HybridFerrobaseSave : HybridFerrobaseSaveSpec(), ActivityEventListener, LifecycleEventListener {
    override val apiVersion: Double = 1.0

    // The one executor of this instance, for the copy.
    private val executor = Executors.newSingleThreadExecutor { task ->
        Thread(task, "FerrobaseSave").apply { isDaemon = true }
    }

    private val lock = Any()
    private var open: Dialog? = null
    private var dialogCount = 0

    // One open dialog. `source` is the file, open since the path check, so the file that is copied is the file that
    // was checked. Each path that ends the dialog closes it.
    private class Dialog(
        val promise: Promise<SaveResult>,
        val context: ReactApplicationContext,
        val source: ParcelFileDescriptor,
        val requestCode: Int,
    ) {
        // Guarded by lock. True after the result, while the copy runs.
        var copying = false
    }

    // Nothing is thrown to JS: each failure is a rejected promise.
    override fun save(request: SaveRequest): Promise<SaveResult> =
        try {
            begin(request)
        } catch (error: Throwable) {
            Promise.rejected(saveError(error))
        }

    private fun begin(request: SaveRequest): Promise<SaveResult> {
        SaveRules.checkRawPath(request.path)
        SaveRules.checkSuggestedName(request.suggestedName)
        SaveRules.checkMimeType(request.mimeType)
        val context = NitroModules.applicationContext
            ?: throw SaveException(ErrorCode.Unsupported, "the React context is not ready")
        val source = openSource(request.path, context)
        val dialog = synchronized(lock) {
            if (open != null) {
                closeQuietly(source)
                throw SaveException(ErrorCode.Busy, "a save dialog is open")
            }
            // Each dialog has its own request code, so a late result of an earlier dialog does not end this one.
            dialogCount = (dialogCount + 1) % REQUEST_CODES
            Dialog(Promise(), context, source, FIRST_REQUEST_CODE + dialogCount).also { open = it }
        }
        // The start runs on the UI thread, as onActivityResult and onHostDestroy do, so no destroy comes between the
        // adds of the listeners and the start of the dialog.
        if (!UiThreadUtil.runOnUiThread { start(dialog, request) }) {
            fail(dialog, SaveException(ErrorCode.Unsupported, "the UI thread does not run"))
        }
        return dialog.promise
    }

    // On the UI thread. An onHostDestroy before this has already taken the dialog and settled it.
    private fun start(dialog: Dialog, request: SaveRequest) {
        if (synchronized(lock) { open !== dialog }) {
            return
        }
        try {
            show(dialog, request)
        } catch (error: Throwable) {
            fail(dialog, error)
        }
    }

    // Ends a dialog that is not in its copy and rejects its promise, when this caller takes it.
    private fun fail(dialog: Dialog, error: Throwable) {
        end(dialog)
        if (take(dialog)) {
            dialog.promise.reject(saveError(error))
        }
    }

    @Suppress("DEPRECATION")
    private fun show(dialog: Dialog, request: SaveRequest) {
        val activity = dialog.context.currentActivity
            ?: throw SaveException(ErrorCode.Unsupported, "there is no current activity to show the save dialog")
        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = request.mimeType
            putExtra(Intent.EXTRA_TITLE, request.suggestedName)
        }
        // The listeners are added before the start, so no result comes before them.
        dialog.context.addActivityEventListener(this)
        dialog.context.addLifecycleEventListener(this)
        try {
            activity.startActivityForResult(intent, dialog.requestCode)
        } catch (error: ActivityNotFoundException) {
            throw SaveException(ErrorCode.Unsupported, "no app on the device can save a document", error)
        }
    }

    override fun onActivityResult(activity: Activity, requestCode: Int, resultCode: Int, data: Intent?) {
        val ours = requestCode >= FIRST_REQUEST_CODE && requestCode < FIRST_REQUEST_CODE + REQUEST_CODES
        val dialog = synchronized(lock) {
            val dialog = open
            if (dialog == null || dialog.copying || dialog.requestCode != requestCode) {
                // A late result of a dialog that has settled. With no open dialog, the listeners are not needed. A
                // dialog that is open (with another code) still needs them.
                if (ours && dialog == null) {
                    NitroModules.applicationContext?.removeActivityEventListener(this)
                    NitroModules.applicationContext?.removeLifecycleEventListener(this)
                }
                return
            }
            dialog.copying = true
            dialog
        }
        dialog.context.removeActivityEventListener(this)
        dialog.context.removeLifecycleEventListener(this)
        val uri = data?.data
        if (resultCode != Activity.RESULT_OK || uri == null) {
            // The user cancelled: not an error.
            end(dialog)
            if (take(dialog)) {
                dialog.promise.resolve(SaveResult(false, null))
            }
            return
        }
        try {
            executor.execute { copy(dialog, uri) }
        } catch (error: RuntimeException) {
            end(dialog)
            deleteDocument(dialog.context.contentResolver, uri)
            if (take(dialog)) {
                dialog.promise.reject(SaveException(ErrorCode.Io, "the copy could not start: ${error.message}", error))
            }
        }
    }

    // The save dialog does not use a new intent.
    override fun onNewIntent(intent: Intent) {}

    override fun onHostResume() {}

    override fun onHostPause() {}

    override fun onHostDestroy() {
        val dialog = takeShown() ?: return
        end(dialog)
        dialog.promise.reject(SaveException(ErrorCode.Unsupported, "the activity stopped while the save dialog was open"))
    }

    // A running copy settles its own promise; executor.shutdown lets it end.
    override fun dispose() {
        val dialog = takeShown()
        if (dialog != null) {
            end(dialog)
            dialog.promise.reject(SaveException(ErrorCode.Unsupported, "the module was released while the save dialog was open"))
        }
        executor.shutdown()
        super.dispose()
    }

    // Takes the open dialog out of `open` when it is not in its copy, in one step under the lock: a result that comes
    // at the same time then finds no dialog. The caller settles the promise.
    private fun takeShown(): Dialog? =
        synchronized(lock) {
            open?.takeIf { !it.copying }?.also { open = null }
        }

    // On the executor: the copy to the new document, in blocks of 64 KiB. A copy error deletes the new document, so
    // that no part of the file stays in the place that the user selected.
    private fun copy(dialog: Dialog, uri: Uri) {
        val resolver = dialog.context.contentResolver
        try {
            val output = resolver.openOutputStream(uri, "wt")
                ?: throw IOException("the provider gave no stream for the document")
            output.use { out ->
                ParcelFileDescriptor.AutoCloseInputStream(dialog.source).use { input ->
                    val buffer = ByteArray(SaveRules.COPY_BLOCK_BYTES)
                    while (true) {
                        val count = input.read(buffer)
                        if (count < 0) {
                            break
                        }
                        out.write(buffer, 0, count)
                    }
                }
            }
            if (take(dialog)) {
                dialog.promise.resolve(SaveResult(true, uri.toString()))
            }
        } catch (error: Throwable) {
            deleteDocument(resolver, uri)
            if (take(dialog)) {
                dialog.promise.reject(
                    SaveException(ErrorCode.Io, "the copy failed: ${error.message ?: error.javaClass.simpleName}", error)
                )
            }
        } finally {
            closeQuietly(dialog.source)
        }
    }

    // A failed delete does not change the result (Io), so it is only logged.
    private fun deleteDocument(resolver: ContentResolver, uri: Uri) {
        try {
            if (!DocumentsContract.deleteDocument(resolver, uri)) {
                Log.w(TAG, "the provider did not delete the document after a failed copy")
            }
        } catch (error: Exception) {
            Log.w(TAG, "the document could not be deleted after a failed copy", error)
        }
    }

    // Resolves the path (the symbolic links too), checks it, and opens the file with O_NOFOLLOW: a link that the last
    // step got after the check fails. Then the open file must be a regular file, and the kernel's path of the open
    // file (/proc/self/fd) must pass the path rule too: a link that a middle step got after the check cannot take the
    // open outside the roots.
    private fun openSource(path: String, context: ReactApplicationContext): ParcelFileDescriptor {
        val roots = listOf(context.cacheDir, context.filesDir).map { local("resolve ${it.name}") { it.canonicalPath } }
        val canonical = local("resolve the path") { File(path).canonicalPath }
        SaveRules.checkCanonicalPath(canonical, roots)
        val fd = try {
            // O_NONBLOCK: an open of a FIFO does not wait. It changes nothing for a regular file.
            Os.open(canonical, OsConstants.O_RDONLY or OsConstants.O_NOFOLLOW or OsConstants.O_NONBLOCK, 0)
        } catch (error: ErrnoException) {
            throw when (error.errno) {
                OsConstants.ENOENT, OsConstants.ENOTDIR -> SaveException(ErrorCode.InvalidPath, "the file does not exist", error)
                OsConstants.ELOOP -> SaveException(ErrorCode.InvalidPath, "the path changed to a link", error)
                else -> SaveException(ErrorCode.Io, "open the file: ${error.message}", error)
            }
        }
        val source = try {
            ParcelFileDescriptor.dup(fd)
        } catch (error: IOException) {
            throw SaveException(ErrorCode.Io, "open the file: ${error.message}", error)
        } finally {
            try {
                Os.close(fd)
            } catch (error: ErrnoException) {
                // The duplicate holds the file; a failed close of the first descriptor leaks nothing more.
            }
        }
        try {
            val stat = local("stat the file") { Os.fstat(source.fileDescriptor) }
            if (!OsConstants.S_ISREG(stat.st_mode)) {
                throw SaveException(ErrorCode.InvalidPath, "the path is not a regular file")
            }
            // The kernel's path of the open file must pass the same rule: then the open object is inside a root, also
            // when a step of the path changed to a link between the check and the open. The rule is applied, not a
            // compare with the checked path, because the kernel can give another form of a path that is inside a
            // root. A removed file (" (deleted)") fails.
            val opened = local("read the path of the open file") { Os.readlink("/proc/self/fd/${source.fd}") }
            SaveRules.checkCanonicalPath(opened, roots)
            return source
        } catch (error: Throwable) {
            closeQuietly(source)
            throw error
        }
    }

    // Removes the listeners and closes the source. Call it only for a dialog that is not in its copy.
    private fun end(dialog: Dialog) {
        dialog.context.removeActivityEventListener(this)
        dialog.context.removeLifecycleEventListener(this)
        closeQuietly(dialog.source)
    }

    // True for the one caller that takes the dialog out of `open`. Only that caller settles the promise.
    private fun take(dialog: Dialog): Boolean =
        synchronized(lock) {
            if (open === dialog) {
                open = null
                true
            } else {
                false
            }
        }

    private fun closeQuietly(source: ParcelFileDescriptor) {
        try {
            source.close()
        } catch (error: IOException) {
            // A read-only descriptor: a close error loses no data.
        }
    }

    private inline fun <T> local(what: String, block: () -> T): T =
        try {
            block()
        } catch (error: IOException) {
            throw SaveException(ErrorCode.Io, "$what: ${error.message ?: error.javaClass.simpleName}", error)
        } catch (error: ErrnoException) {
            throw SaveException(ErrorCode.Io, "$what: ${error.message ?: error.javaClass.simpleName}", error)
        }

    private fun saveError(error: Throwable): SaveException =
        when (error) {
            is SaveException -> error
            else -> SaveException(ErrorCode.Io, "an unexpected error: ${error.message ?: error.javaClass.simpleName}", error)
        }

    private companion object {
        const val TAG = "FerrobaseSave"

        // The request codes are 0x4600-0x46FF: 16-bit codes, because an AndroidX activity refuses a larger one.
        const val FIRST_REQUEST_CODE = 0x4600
        const val REQUEST_CODES = 0x100
    }
}
