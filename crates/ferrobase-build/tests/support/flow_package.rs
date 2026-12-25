//! The text of a package file with Flow types and no `@flow` comment, for the tests of the native build, native dev and
//! the web build.

/// The package's entry, with Flow types and no `@flow` comment (as `react-native-blob-util` 0.25.1 ships). It imports a
/// type from `./t` (`export type T = string`).
pub const TYPED_INDEX: &str = "import type { T } from './t'\nexport function addCode(code: string, error: Error): Error { error.code = code; return error }\nexport const MARKER_TYPED: string = 'MARKER_TYPED'\n";
