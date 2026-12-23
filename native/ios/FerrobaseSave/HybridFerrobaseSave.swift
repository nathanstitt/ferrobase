import Foundation
import NitroModules
import UIKit

private typealias SaveError = SaveRules.SaveError

// The iOS code of FerrobaseSave: the system save dialog (UIDocumentPickerViewController for export) for one file below
// the caches or the documents directory of the app. The rules (path, name, MIME type) are in SaveRules.swift; the
// Android code (HybridFerrobaseSave.kt) has the same rules.
//
// The file is first copied to a private temporary directory (mode 0700) with the suggested name, because the dialog
// shows the name of the file that it gets. The system then copies that file to the place that the user selects
// (asCopy). The temporary directory is removed when the dialog closes.
//
// Threads: save runs on the JS thread and checks the request. All dialog state is used only on the main thread
// (SaveState, SaveDialog). The private copy is made on `SaveFiles.queue`.
class HybridFerrobaseSave: HybridFerrobaseSaveSpec {
    var apiVersion: Double { 1 }

    private let state = SaveState()

    // Nothing is thrown to JS: each failure is a rejected promise.
    func save(request: SaveRequest) throws -> Promise<SaveResult> {
        let path = request.path
        let suggestedName = request.suggestedName
        do {
            try SaveRules.checkRawPath(path)
            try SaveRules.checkSuggestedName(suggestedName)
            try SaveRules.checkMimeType(request.mimeType)
        } catch {
            return Promise.rejected(withError: SaveFiles.jsError(error))
        }
        let promise = Promise<SaveResult>()
        let state = state
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                state.begin(path: path, suggestedName: suggestedName, promise: promise)
            }
        }
        return promise
    }
}

// The one open dialog of a module instance. Used only on the main thread.
@MainActor
private final class SaveState {
    var open: SaveDialog?

    // Nitro can make the module on any thread. The init touches no main-thread state.
    nonisolated init() {}

    // A second save while a picker is on screen (or the private copy is being made) gives Busy. A picker that left
    // the screen with no delegate call (a dismiss by app code that onGone did not see) is settled here as saved
    // false, so Busy does not stay for good. No timer is needed.
    func begin(path: String, suggestedName: String, promise: Promise<SaveResult>) {
        // When it settles, finish clears `open`.
        open?.settleIfStale()
        if open != nil {
            promise.reject(withError: SaveFiles.jsError(SaveError(.busy, "a save dialog is open")))
            return
        }
        let dialog = SaveDialog(promise: promise, state: self)
        open = dialog
        SaveFiles.queue.async {
            let prepared = Result { try SaveFiles.privateCopy(path: path, suggestedName: suggestedName) }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    dialog.present(prepared)
                }
            }
        }
    }
}

// The picker of a save. It tells the dialog when app code dismisses its presenter or an ancestor: then no delegate
// method comes. When the user picks or cancels, the picker dismisses itself (the override below), and a delegate
// method follows. For export, the picked URLs come back over XPC, so didPickDocumentsAt can come after
// viewDidDisappear and after the next turn of the main loop. So onGone is not called after a dismiss by the picker
// itself: it would resolve saved false for a file that the system saved. The async hop lets a delegate method that
// comes in the same turn settle first (finish is idempotent). Task 8 logs the real order on a device.
// The flag is set only for a dismiss of the picker itself (SaveRules.marksSelfDismiss): a dismiss call that closes a
// child of the picker leaves the picker on screen. When app code dismisses the picker itself, onGone does not come;
// the next save then finds the picker stale (SaveDialog.settleIfStale).
private final class SavePicker: UIDocumentPickerViewController {
    var onGone: (() -> Void)?
    private var dismissingItself = false

    override func dismiss(animated flag: Bool, completion: (() -> Void)? = nil) {
        if SaveRules.marksSelfDismiss(hasPresentedChild: presentedViewController != nil) {
            dismissingItself = true
        }
        super.dismiss(animated: flag, completion: completion)
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        let gone = SaveRules.reportsGone(
            dismissingItself: dismissingItself, isBeingDismissed: isBeingDismissed,
            hasPresenter: presentingViewController != nil
        )
        if gone {
            DispatchQueue.main.async { [weak self] in
                self?.onGone?()
            }
        }
    }
}

// One dialog: it owns the promise, the private copy and the picker. The picker holds its delegate weakly, so the
// dialog holds itself (keepAlive) until it settles; then the module can be released while a dialog is open, and the
// promise still settles. The close of the picker settles the promise, exactly once (finish): a cancel, a pick, a
// swipe down, a dismiss by app code (SavePicker.onGone), a present that UIKit refused, or a stale picker that the next
// save finds (settleIfStale). Each of them removes the private copy.
@MainActor
private final class SaveDialog: NSObject, UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate {
    private let promise: Promise<SaveResult>
    private weak var state: SaveState?
    private var copy: SaveFiles.PrivateCopy?
    private var picker: SavePicker?
    private var settled = false
    private var keepAlive: SaveDialog?

    init(promise: Promise<SaveResult>, state: SaveState) {
        self.promise = promise
        self.state = state
        super.init()
        keepAlive = self
    }

    func present(_ prepared: Result<SaveFiles.PrivateCopy, Error>) {
        let copy: SaveFiles.PrivateCopy
        switch prepared {
        case let .success(made):
            copy = made
            self.copy = made
        case let .failure(error):
            finish(.failure(error))
            return
        }
        guard let presenter = Self.presenter() else {
            finish(.failure(SaveError(.unsupported, "there is no foreground window scene with a view controller to present from")))
            return
        }
        let picker = SavePicker(forExporting: [copy.file], asCopy: true)
        picker.delegate = self
        picker.presentationController?.delegate = self
        picker.shouldShowFileExtensions = true
        picker.onGone = { [weak self] in
            self?.finish(.success(SaveResult(saved: false, uri: nil)))
        }
        self.picker = picker
        presenter.present(picker, animated: true)
        // UIKit sets presentingViewController in present. When it is nil, UIKit refused the present, and no delegate
        // method will come.
        if picker.presentingViewController == nil {
            finish(.failure(SaveError(.unsupported, "the save dialog could not be presented")))
        }
    }

    // At a new save: settles this dialog as saved false when its picker was shown and is no longer on screen
    // (SaveRules.isStalePicker). Then no delegate method will come. finish removes the private copy.
    func settleIfStale() {
        guard !settled else {
            return
        }
        let stale = SaveRules.isStalePicker(
            shown: picker != nil, hasPresenter: picker?.presentingViewController != nil,
            inWindow: picker?.viewIfLoaded?.window != nil
        )
        if stale {
            finish(.success(SaveResult(saved: false, uri: nil)))
        }
    }

    // A swipe down closes the picker (as One's HybridOneImagePicker): not an error.
    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        finish(.success(SaveResult(saved: false, uri: nil)))
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        // The user cancelled: not an error.
        finish(.success(SaveResult(saved: false, uri: nil)))
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        finish(.success(SaveResult(saved: true, uri: urls.first?.absoluteString)))
    }

    private func finish(_ result: Result<SaveResult, Error>) {
        if settled {
            return
        }
        settled = true
        picker?.delegate = nil
        picker?.presentationController?.delegate = nil
        picker?.onGone = nil
        picker = nil
        if let copy {
            SaveFiles.queue.async {
                SaveFiles.remove(copy)
            }
        }
        if state?.open === self {
            state?.open = nil
        }
        switch result {
        case let .success(value):
            promise.resolve(withResult: value)
        case let .failure(error):
            promise.reject(withError: SaveFiles.jsError(error))
        }
        // Last: the dialog can be released after this line.
        keepAlive = nil
    }

    // The top view controller of the key window of the foreground-active window scene, walked along
    // presentedViewController. nil when it cannot present now (as One's oneNativePresentingViewController), so that
    // UIKit does not refuse the present (present also checks presentingViewController after it).
    private static func presenter() -> UIViewController? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        guard let scene = scenes.first(where: { $0.activationState == .foregroundActive }) else {
            return nil
        }
        var top = scene.keyWindow?.rootViewController
        while let presented = top?.presentedViewController {
            top = presented
        }
        guard let top, top.view.window != nil, !top.isBeingDismissed, !top.isBeingPresented,
              top.transitionCoordinator == nil
        else {
            return nil
        }
        return top
    }
}

// The file work of FerrobaseSave, on `queue`.
private enum SaveFiles {
    static let queue = DispatchQueue(label: "FerrobaseSave")

    // A private copy: the file has the suggested name, in a new directory of its own.
    struct PrivateCopy {
        let dir: URL
        let file: URL
    }

    // Resolves the path (realpath: the symbolic links too) and checks it against the resolved roots. It opens the
    // file with O_NOFOLLOW_ANY (the resolved path has no link, so a link in any step that came after the check
    // fails) and checks that the open file is a regular file. Then it copies from that descriptor, so the file that
    // is copied is the file that was checked.
    static func privateCopy(path: String, suggestedName: String) throws -> PrivateCopy {
        let roots = [FileManager.SearchPathDirectory.cachesDirectory, .documentDirectory].compactMap(rootOf)
        guard let canonical = realPath(path) else {
            let code = errno
            if code == ENOENT || code == ENOTDIR {
                throw SaveError(.invalidPath, "the file does not exist")
            }
            throw posixError("resolve the path", code)
        }
        try SaveRules.checkCanonicalPath(canonical, roots: roots)
        // O_NONBLOCK: an open of a FIFO does not wait. It changes nothing for a regular file.
        // O_NOFOLLOW_ANY also covers the last step. With O_NOFOLLOW too, open fails with EINVAL.
        let source = open(canonical, O_RDONLY | O_NOFOLLOW_ANY | O_NONBLOCK | O_CLOEXEC)
        if source < 0 {
            let code = errno
            switch code {
            case ENOENT, ENOTDIR:
                throw SaveError(.invalidPath, "the file does not exist")
            case ELOOP:
                throw SaveError(.invalidPath, "the path changed to a link")
            default:
                throw posixError("open the file", code)
            }
        }
        defer { _ = close(source) }
        var info = stat()
        if fstat(source, &info) != 0 {
            throw posixError("stat the file", errno)
        }
        if (info.st_mode & S_IFMT) != S_IFREG {
            throw SaveError(.invalidPath, "the path is not a regular file")
        }

        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("ferrobase-save-\(UUID().uuidString)", isDirectory: true)
        if mkdir(dir.path, privateDirMode) != 0 {
            throw posixError("make the temporary directory", errno)
        }
        let made = PrivateCopy(dir: dir, file: dir.appendingPathComponent(suggestedName, isDirectory: false))
        do {
            try copyBytes(from: source, to: made.file.path)
            return made
        } catch {
            remove(made)
            throw error
        }
    }

    static func remove(_ copy: PrivateCopy) {
        // The directory is in the temporary directory of the app, which the system also clears.
        try? FileManager.default.removeItem(at: copy.dir)
    }

    // Copies in blocks of 64 KiB to a new file (O_EXCL | O_NOFOLLOW, mode 0600). A failed close is an error too.
    private static func copyBytes(from source: Int32, to path: String) throws {
        let target = open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, privateFileMode)
        if target < 0 {
            throw posixError("create the private copy", errno)
        }
        var targetOpen = true
        defer {
            if targetOpen {
                _ = close(target)
            }
        }
        var buffer = [UInt8](repeating: 0, count: copyBlockBytes)
        while true {
            let count = buffer.withUnsafeMutableBytes { read(source, $0.baseAddress, copyBlockBytes) }
            if count < 0 {
                if errno == EINTR {
                    continue
                }
                throw posixError("read the file", errno)
            }
            if count == 0 {
                break
            }
            var written = 0
            while written < count {
                let step = buffer.withUnsafeBytes { write(target, $0.baseAddress! + written, count - written) }
                if step < 0 {
                    if errno == EINTR {
                        continue
                    }
                    throw posixError("write the private copy", errno)
                }
                written += step
            }
        }
        targetOpen = false
        if close(target) != 0 {
            throw posixError("close the private copy", errno)
        }
    }

    // The resolved path of a root, or nil when the app has no such directory: then no path is below it.
    private static func rootOf(_ kind: FileManager.SearchPathDirectory) -> String? {
        guard let url = FileManager.default.urls(for: kind, in: .userDomainMask).first else {
            return nil
        }
        return realPath(url.path)
    }

    // realpath(3), or nil with errno set.
    private static func realPath(_ path: String) -> String? {
        guard let resolved = realpath(path, nil) else {
            return nil
        }
        defer { free(resolved) }
        return String(cString: resolved)
    }

    static func jsError(_ error: Error) -> Error {
        let failure = error as? SaveError ?? SaveError(.io, "an unexpected error: \(error.localizedDescription)")
        return RuntimeError.error(withMessage: failure.message)
    }

    private static func posixError(_ what: String, _ code: Int32) -> SaveError {
        SaveError(.io, "\(what): \(String(cString: strerror(code)))")
    }

    private static let copyBlockBytes = 64 * 1024
    // 0700 and 0600: only the owner.
    private static let privateDirMode: mode_t = 0o700
    private static let privateFileMode: mode_t = 0o600
}
