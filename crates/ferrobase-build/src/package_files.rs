//! What the bundles of `manifest.ts` and of `schema.ts` share: the check of the package directory name, and the one
//! resolver of a relative import. A file that a bundle reads lies inside its package directory after its links are
//! followed; a link to a file outside is refused with a fixed error.
use std::path::{Path, PathBuf};

use rolldown::plugin::{HookResolveIdArgs, HookResolveIdOutput, PluginContext, PluginContextResolveOptions};

use crate::schema_bundle::{Reads, is_relative};

/// True for the name of a package directory: `^[a-z][a-z0-9]{0,31}$`, one normal path part. The bundles check it before
/// they join it to a path, so that `..` or `a/b` never leaves `packages/`. The reserved names are not checked here: they
/// are a rule of the package set.
#[must_use]
pub fn is_package_directory(text: &str) -> bool {
    let mut bytes = text.bytes();
    text.len() <= 32 && matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'))
}

/// An import that a bundle refuses.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Refusal {
    /// The importer (an absolute path) imports `import`, which is not allowed.
    Import { importer: String, import: String },
    /// A file of the package, with the path in the package, is a link to a file outside it.
    Outside { file: String },
}

/// The path of `file` in `root`, with `/`.
pub(crate) fn within(root: &Path, file: &Path) -> String {
    file.strip_prefix(root).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

/// The one resolver of an import of a file of a package (or of the builder's directory) whose root is `root`
/// (canonical). Only a relative import is allowed, and the file that it names must lie in `root` after its links are
/// followed; a path that does not resolve is left to Rolldown, which reports it as an unresolved import.
///
/// # Errors
/// The outer error is the resolver's own failure; the inner one is the refusal.
pub(crate) async fn resolve_in_root(
    ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
    importer: &str,
    root: &Path,
    reads: &Reads,
) -> anyhow::Result<Result<Option<HookResolveIdOutput>, Refusal>> {
    let import = || Refusal::Import { importer: importer.to_string(), import: args.specifier.to_string() };
    if !is_relative(args.specifier) {
        return Ok(Err(import()));
    }
    let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
    let Ok(resolved) = ctx.resolve(args.specifier, Some(importer), Some(options)).await? else {
        let resolver = ctx.resolver().clone_default_resolver();
        reads.missing_import(Some(importer), args.specifier, resolver.options());
        return Ok(Ok(None));
    };
    if Path::new(resolved.id.as_str()).starts_with(root) {
        return Ok(Ok(Some(HookResolveIdOutput::from_id(resolved.id.as_str()))));
    }
    // The resolver follows links. When the path as written is in the package, the file that it names is a link out;
    // else the import leaves the package by its own path.
    let written: PathBuf = Path::new(importer).parent().map(|dir| crate::sources::normalize(&dir.join(args.specifier))).unwrap_or_default();
    if written.starts_with(root) {
        return Ok(Err(Refusal::Outside { file: within(root, &written) }));
    }
    Ok(Err(import()))
}
