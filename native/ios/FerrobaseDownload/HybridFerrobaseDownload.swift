import NitroModules

// The iOS code of FerrobaseDownload. Task 4 of the native-modules plan writes it; until then start rejects.
class HybridFerrobaseDownload: HybridFerrobaseDownloadSpec {
    var apiVersion: Double { 1 }

    func start(id: Double, request: DownloadRequest, onProgress: @escaping (_ received: Double, _ total: Double) -> Void) throws -> Promise<DownloadResult> {
        return Promise.rejected(withError: RuntimeError.error(withMessage: "Unsupported: FerrobaseDownload.start is not implemented"))
    }

    func cancel(id: Double) throws {}
}
