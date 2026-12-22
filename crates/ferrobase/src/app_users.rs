//! The app's own migrations: the files of `<app>/migrations`, which add (and drop) the columns of the extra fields of
//! `users` that `<app>/users.ts` declares. Their owner in the ledger is the app, [`PackageName::app`].
use std::path::Path;

use anyhow::Context;
use ferrobase_data::PackageName;
use ferrobase_migrate::PackageMigrations;

/// The migrations of the app in `app_dir`: the files of `<app>/migrations`, none when the directory does not exist. The
/// binary always passes this set to the runner, so that a ledger row of the app with no file stops the start.
///
/// # Errors
///
/// A file name that is not `NNNN_<name>.sql`, a link that leaves the app, and an I/O error.
pub(crate) fn app_migrations(app_dir: &Path) -> anyhow::Result<PackageMigrations> {
    let dir = app_dir.join("migrations");
    PackageMigrations::from_dir(PackageName::app(), &dir).with_context(|| format!("cannot read the app's migrations in {}", dir.display()))
}
