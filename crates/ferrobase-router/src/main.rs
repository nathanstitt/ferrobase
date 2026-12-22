//! The binary `ferrobase-router`. This part reads and checks the settings and the root directory; the later tasks of
//! plan 9-2 add the store, the shards, the front and the commands.
use std::{path::PathBuf, process::ExitCode};

use clap::Parser;
use ferrobase_router::{
    root::Root,
    settings::{HostSystem, RouterSettings},
};

/// The router of many orgs.
#[derive(Parser)]
#[command(name = "ferrobase-router", version)]
struct Args {
    /// The root directory: `router.toml`, the control database and the directories of the orgs and the shards.
    #[arg(long)]
    root: PathBuf,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let checked = RouterSettings::load(&args.root)
        .map_err(|error| error.to_string())
        .and_then(|settings| settings.check_uids(&HostSystem).map_err(|error| error.to_string()))
        .and_then(|mode| Root::check(&args.root, mode).map_err(|error| error.to_string()));
    match checked {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ferrobase-router: {error}");
            ExitCode::FAILURE
        }
    }
}
