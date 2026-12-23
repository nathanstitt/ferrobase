import { getFerrobaseDownload } from '@ferrobase/native'

// FerrobaseDownload on Android and iOS: the hybrid object of @ferrobase/native. The example is a start with an empty
// file name, which rejects before any request (InvalidName on Android; Unsupported on iOS until Task 4). Task 6
// replaces this file with @ferrobase/client/files.
export async function ferrobaseDownloadExample(): Promise<void> {
    await getFerrobaseDownload().start(
        0,
        { url: 'https://example.invalid/', headers: [], dir: 'cache', fileName: '', overwrite: false },
        () => {}
    )
}
