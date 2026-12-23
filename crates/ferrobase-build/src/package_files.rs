//! What the bundles of `manifest.ts` and of `schema.ts` share: the check of the package directory name, and the one
//! resolver of a relative import. A file that a bundle reads lies inside its package directory after its links are
//! followed; a link to a file outside is refused with a fixed error.
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rolldown::plugin::{HookResolveIdArgs, HookResolveIdOutput, PluginContext, PluginContextResolveOptions};
use rolldown::{BundlerOptions, BundlerTransformOptions, InputItem, OutputFormat, Platform, ResolveOptions};

use crate::error::{BuildError, io};
use crate::schema_bundle::{EXTENSIONS, Reads, is_relative};

/// True for the name of a package directory: `^[a-z][a-z0-9]{0,31}$`, one normal path part. The bundles check it before
/// they join it to a path, so that `..` or `a/b` never leaves `packages/`. The reserved names are not checked here: they
/// are a rule of the package set.
#[must_use]
pub fn is_package_directory(text: &str) -> bool {
    let mut bytes = text.bytes();
    text.len() <= 32 && matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'))
}

/// The file name that errors show, and the reasons, for a package directory name that is refused. The name is clipped
/// and escaped so that it is safe to print.
pub(crate) fn directory_refusal(text: &str, file: &str) -> (String, Vec<String>) {
    let shown: String = text.chars().take(40).flat_map(char::escape_debug).collect();
    (format!("packages/{shown}/{file}"), vec!["the package directory name must match ^[a-z][a-z0-9]{0,31}$".to_string()])
}

/// The file that `linked` leads to when its links are followed, which must lie in `package` (canonical).
///
/// # Errors
/// `BuildError::PackageFileOutside` for a link to a file outside the package; `BuildError::Io` for a path that does not
/// resolve.
pub(crate) fn canonical_in_package(linked: &Path, package: &Path, label: &str, file_name: &str) -> Result<PathBuf, BuildError> {
    let file = linked.canonicalize().map_err(io("read", linked))?;
    if file.starts_with(package) {
        Ok(file)
    } else {
        Err(BuildError::PackageFileOutside { package: label.to_string(), file: file_name.to_string() })
    }
}

/// The first, in name order, of the files that the plugin found to be links out of the package.
pub(crate) fn first_outside(outside: &Mutex<Vec<String>>) -> Option<String> {
    let mut files = std::mem::take(&mut *outside.lock().unwrap_or_else(PoisonError::into_inner));
    files.sort();
    files.into_iter().next()
}

/// The Rolldown options that both bundles use: one IIFE for the neutral platform, with the entry virtual module.
pub(crate) fn bundler_options(app: &Path, out: &Path, name: &str, entry: &str) -> BundlerOptions {
    BundlerOptions {
        input: Some(vec![InputItem { name: Some(name.into()), import: entry.into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Iife),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        resolve: Some(ResolveOptions {
            extensions: Some(EXTENSIONS.map(String::from).to_vec()),
            // The resolver adds `import` for an import and `require` for a `require()`.
            condition_names: Some(["default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            ..Default::default()
        }),
        // Keep an unused value import, so that a wrong path in it fails.
        transform: Some(BundlerTransformOptions {
            typescript: Some(rolldown::TypeScriptOptions { only_remove_type_imports: Some(true), ..Default::default() }),
            ..Default::default()
        }),
        ..Default::default()
    }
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
/// followed; a path that does not resolve is left to Rolldown, which reports it as an unresolved import. `reads` gets
/// the paths that would resolve it, inside `app` (canonical) or `root`.
///
/// # Errors
/// The outer error is the resolver's own failure; the inner one is the refusal.
pub(crate) async fn resolve_in_root(
    ctx: &PluginContext,
    args: &HookResolveIdArgs<'_>,
    importer: &str,
    app: &Path,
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
        reads.missing_import(Some(importer), args.specifier, &[app.to_path_buf(), root.to_path_buf()], resolver.options());
        return Ok(Ok(None));
    };
    if Path::new(resolved.id.as_str()).starts_with(root) {
        return Ok(Ok(Some(HookResolveIdOutput::from_id(resolved.id.as_str()))));
    }
    // The resolver follows links. When the path as written is in the package, the file that it names is a link out;
    // else the import leaves the package by its own path.
    let written: PathBuf = Path::new(importer).parent().map_or_default(|dir| crate::sources::normalize(&dir.join(args.specifier)));
    if written.starts_with(root) {
        return Ok(Err(Refusal::Outside { file: within(root, &written) }));
    }
    Ok(Err(import()))
}
