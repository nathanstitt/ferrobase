//! The binary `ferrobase-router`: `serve` runs the router; `org …` and `shard …` are the CLI of the operator, which sends
//! one op to the admin socket `<root>/control/admin.sock` of a running router (ruling 32: run it as the router's user
//! or as root).
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use ferrobase_router::{
    admin::{self, AdminOp, PackageCommand},
    helper::{self, HelperArgs, HelperConfig},
};
use ferrobase_sync::time::SystemTimer;

/// The router of many orgs.
#[derive(Parser)]
#[command(name = "ferrobase-router", version)]
struct Args {
    /// The root directory: `router.toml`, the control database and the directories of the orgs and the shards.
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the router until SIGTERM or SIGINT.
    Serve,
    /// The orgs.
    Org {
        #[command(subcommand)]
        op: OrgCommand,
    },
    /// The shards.
    Shard {
        #[command(subcommand)]
        op: ShardCommand,
    },
    /// The rollouts of a binary of <root>/bin/ (named ferrobase-<sha256>).
    Upgrade {
        #[command(subcommand)]
        op: UpgradeCommand,
    },
    /// The root helper: run it as root (systemd starts it before the router). It serves the router's uid only, on
    /// <root>/helper/helper.sock, and does the steps that need root: the change of owner of a directory, the start of a
    /// child with a uid of the range, a signal to a child, the cgroup files and the seal of a build. It needs Linux and
    /// --cgroup-root (a delegated cgroup v2 directory).
    Helper(HelperArgs),
}

#[derive(Subcommand)]
enum OrgCommand {
    /// Makes an org and its first superuser.
    Create {
        /// The slug: the host label and the directory name of the org.
        slug: String,
        /// The plan (a section `[plans.<name>]` of `router.toml`).
        #[arg(long)]
        plan: String,
        /// The app (a key of `[apps]` of `router.toml`).
        #[arg(long)]
        app: String,
        /// The address of the first superuser.
        #[arg(long)]
        owner_email: String,
    },
    /// Each org.
    List,
    /// One org.
    Show {
        /// The slug.
        slug: String,
    },
    /// Closes an active org; it does not open until `org resume`.
    Suspend {
        /// The slug.
        slug: String,
    },
    /// Lets a suspended org open again.
    Resume {
        /// The slug.
        slug: String,
    },
    /// Hides an org (a drill org): the front gives it the 404 page.
    Hide {
        /// The slug.
        slug: String,
    },
    /// Shows a hidden org again.
    Unhide {
        /// The slug.
        slug: String,
    },
    /// Archives an org and closes it; its directory stays until `org purge`. The slug is never free again.
    Delete {
        /// The slug.
        slug: String,
    },
    /// Deletes the directory of an archived org, with its local backups.
    Purge {
        /// The slug.
        slug: String,
        /// The slug again, to confirm the delete.
        #[arg(long)]
        confirm: String,
    },
    /// Gives an org another plan.
    Plan {
        /// The slug.
        slug: String,
        /// The name of the new plan.
        plan: String,
        /// Applies the plan now: the router closes the org, builds it and opens it, so the org is offline for the build.
        #[arg(long)]
        now: bool,
    },
    /// Runs a package operation on an org; the org is offline for the operation.
    Package {
        /// The slug.
        slug: String,
        /// The command.
        #[arg(value_enum)]
        command: PackageCommand,
        /// The package specs (for `grant` and `revoke`: `<package:capability>`).
        specs: Vec<String>,
        /// Grants a capability: `<package:capability>`.
        #[arg(long = "grant")]
        grants: Vec<String>,
        /// Grants each capability that the packages ask for.
        #[arg(long)]
        grant_all: bool,
        /// Shows the plan of the operation and changes nothing.
        #[arg(long)]
        dry_run: bool,
        /// Permits an operation that deletes data.
        #[arg(long)]
        allow_data_loss: bool,
        /// Permits an operation when the files of a package are gone.
        #[arg(long)]
        files_gone: bool,
    },
    /// The events of an org.
    Events {
        /// The slug.
        slug: String,
    },
    /// Moves an open org to another shard of its key: it is read-only, then offline for the close and the open.
    Move {
        /// The slug.
        slug: String,
        /// The name of the target shard (see `shard list`); with no name, the router picks a shard.
        #[arg(long)]
        shard: Option<String>,
    },
    /// The custom host names of an org (for example `shop.example`): a name routes only after its DNS proof.
    Hostname {
        #[command(subcommand)]
        op: HostnameCommand,
    },
    /// The mail domains of an org (for example `shop.example`): a domain routes MX mail only after its MX and TXT
    /// proofs.
    Domain {
        #[command(subcommand)]
        op: DomainCommand,
    },
}

#[derive(Subcommand)]
enum DomainCommand {
    /// Adds a pending mail domain; the answer gives its MX and TXT records.
    Add {
        /// The slug.
        slug: String,
        /// The mail domain.
        name: String,
    },
    /// Checks the MX and TXT proofs of a mail domain now; a proof also moves a domain that another org holds.
    Verify {
        /// The slug.
        slug: String,
        /// The mail domain.
        name: String,
    },
    /// Removes a mail domain of the org.
    Remove {
        /// The slug.
        slug: String,
        /// The mail domain.
        name: String,
    },
    /// Each mail domain of the org, with its state and the records of its proof.
    List {
        /// The slug.
        slug: String,
    },
}

#[derive(Subcommand)]
enum HostnameCommand {
    /// Adds a pending name; the answer gives the DNS records of its proof.
    Add {
        /// The slug.
        slug: String,
        /// The host name.
        name: String,
    },
    /// Checks the DNS proof of a name now; a proof also moves a name that another org holds.
    Verify {
        /// The slug.
        slug: String,
        /// The host name.
        name: String,
    },
    /// Removes a name of the org.
    Remove {
        /// The slug.
        slug: String,
        /// The host name.
        name: String,
    },
    /// Makes a verified name the primary name of the org (its public URL from the next open).
    Primary {
        /// The slug.
        slug: String,
        /// The host name.
        #[arg(required_unless_present = "clear")]
        name: Option<String>,
        /// Clears the primary name: the public URL is `<slug>.<base>` again.
        #[arg(long, conflicts_with = "name")]
        clear: bool,
    },
    /// Each name of the org, with its state and the records of its proof.
    List {
        /// The slug.
        slug: String,
    },
}

#[derive(Subcommand)]
enum UpgradeCommand {
    /// Starts a rollout: each open org moves to a shard of the binary, each closed org gets a copy and the binary.
    Start {
        /// The SHA-256 in lower hex of the binary.
        #[arg(long)]
        binary: String,
        /// The most orgs at one time (default 2, at most router.moves.concurrency).
        #[arg(long)]
        parallel: Option<u32>,
        /// The slugs of the orgs (default: each active org with another binary).
        #[arg(long, num_args = 1..)]
        orgs: Option<Vec<String>>,
    },
    /// The open (or else the last) rollout and its orgs.
    Status,
    /// Halts the active rollout; a step that runs ends first.
    Halt,
    /// Makes the halted rollout active again.
    Resume,
    /// Moves an org back to the binary that it had at the start of its last rollout.
    Revert {
        /// The slug of the org.
        slug: String,
    },
}

/// The admin op of an `upgrade` command.
fn upgrade_op(command: UpgradeCommand) -> AdminOp {
    match command {
        UpgradeCommand::Start { binary, parallel, orgs } => AdminOp::UpgradeStart { binary, parallel, orgs },
        UpgradeCommand::Status => AdminOp::UpgradeStatus,
        UpgradeCommand::Halt => AdminOp::UpgradeHalt,
        UpgradeCommand::Resume => AdminOp::UpgradeResume,
        UpgradeCommand::Revert { slug } => AdminOp::UpgradeRevert { slug },
    }
}

#[derive(Subcommand)]
enum ShardCommand {
    /// Each shard.
    List,
    /// Moves each org of a shard to other shards of its key, one at a time, then stops it; meanwhile it gets no new org.
    Drain {
        /// The name of the shard (see `shard list`).
        name: String,
    },
}

/// The admin op of an `org` command.
fn org_op(command: OrgCommand) -> AdminOp {
    match command {
        OrgCommand::Create { slug, plan, app, owner_email } => AdminOp::OrgCreate { slug, plan, app, owner_email },
        OrgCommand::List => AdminOp::OrgList,
        OrgCommand::Show { slug } => AdminOp::OrgShow { slug },
        OrgCommand::Suspend { slug } => AdminOp::OrgSuspend { slug },
        OrgCommand::Resume { slug } => AdminOp::OrgResume { slug },
        OrgCommand::Hide { slug } => AdminOp::OrgHide { slug },
        OrgCommand::Unhide { slug } => AdminOp::OrgUnhide { slug },
        OrgCommand::Delete { slug } => AdminOp::OrgDelete { slug },
        OrgCommand::Purge { slug, confirm } => AdminOp::OrgPurge { slug, confirm },
        OrgCommand::Plan { slug, plan, now } => AdminOp::OrgPlan { slug, plan, now },
        OrgCommand::Package { slug, command, specs, grants, grant_all, dry_run, allow_data_loss, files_gone } => {
            AdminOp::OrgPackage { slug, command, specs, grants, grant_all, dry_run, allow_data_loss, files_gone }
        }
        OrgCommand::Events { slug } => AdminOp::OrgEvents { slug },
        OrgCommand::Move { slug, shard } => AdminOp::OrgMove { slug, shard },
        OrgCommand::Hostname { op } => match op {
            HostnameCommand::Add { slug, name } => AdminOp::OrgHostnameAdd { slug, name },
            HostnameCommand::Verify { slug, name } => AdminOp::OrgHostnameVerify { slug, name },
            HostnameCommand::Remove { slug, name } => AdminOp::OrgHostnameRemove { slug, name },
            HostnameCommand::Primary { slug, name, clear: _ } => AdminOp::OrgHostnamePrimary { slug, name },
            HostnameCommand::List { slug } => AdminOp::OrgHostnameList { slug },
        },
        OrgCommand::Domain { op } => match op {
            DomainCommand::Add { slug, name } => AdminOp::OrgDomainAdd { slug, name },
            DomainCommand::Verify { slug, name } => AdminOp::OrgDomainVerify { slug, name },
            DomainCommand::Remove { slug, name } => AdminOp::OrgDomainRemove { slug, name },
            DomainCommand::List { slug } => AdminOp::OrgDomainList { slug },
        },
    }
}

/// Sends `op` to the router of `root`: the result as JSON on stdout, or the error on stderr.
async fn send(root: &Path, op: AdminOp) -> ExitCode {
    match admin::call(root, &op).await {
        Ok(answer) if answer.ok => {
            let result = answer.result.unwrap_or_default();
            println!("{}", serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()));
            ExitCode::SUCCESS
        }
        Ok(answer) => {
            let (code, message) = answer.error.map_or_else(|| ("unknown".to_owned(), String::new()), |error| (error.code, error.message));
            eprintln!("ferrobase-router: {code}: {message}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("ferrobase-router: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `command` for the root `root`.
async fn run(root: &Path, command: Command) -> ExitCode {
    match command {
        Command::Serve => {
            let served = match ferrobase_router::serve::init_log() {
                Ok(delivery) => ferrobase_router::serve::run(root, Some(delivery)).await,
                Err(error) => Err(error),
            };
            match served {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("ferrobase-router: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Org { op } => send(root, org_op(op)).await,
        Command::Shard { op: ShardCommand::List } => send(root, AdminOp::ShardList).await,
        Command::Shard { op: ShardCommand::Drain { name } } => send(root, AdminOp::ShardDrain { name }).await,
        Command::Upgrade { op } => send(root, upgrade_op(op)).await,
        Command::Helper(args) => {
            init_helper_log();
            match helper::serve(HelperConfig::from_args(root.to_path_buf(), args), std::sync::Arc::new(SystemTimer)).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    tracing::error!(error = %error, "the root helper stops");
                    eprintln!("ferrobase-router helper: {error}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

/// The log of the root helper: stderr only (journald), with no database (it writes no file in a directory of the
/// router's uid). `RUST_LOG` sets the filter; the default is `info`.
fn init_helper_log() {
    use tracing_subscriber::util::SubscriberInitExt as _;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(false).finish().init();
}

fn main() -> ExitCode {
    // The router and the root helper (`helper`, the same binary) bind their own sockets: a socket activation is refused,
    // so that its sockets are not left unused in silence (ruling R-6-D1b).
    let listen_pid = std::env::var_os("LISTEN_PID");
    if let Err(error) = ferrobase_router::fds::refuse_socket_activation(listen_pid.as_deref(), std::process::id()) {
        eprintln!("ferrobase-router: {error}");
        return ExitCode::FAILURE;
    }
    // Each file and directory that the router makes is of its own uid only, from the first one (ruling 3, checklist 43).
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    let args = Args::parse();
    let Some(root) = args.root else {
        eprintln!("ferrobase-router: --root <dir> is required");
        return ExitCode::FAILURE;
    };
    if !root.is_absolute() {
        eprintln!("ferrobase-router: the root {} is not an absolute path", root.display());
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("ferrobase-router: cannot start the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(run(&root, args.command));
    // A drop of the runtime waits with no bound for each blocking task; the stop of `serve` has a bound, so its end
    // has one too (ruling 57: each child already got its kill).
    runtime.shutdown_timeout(ferrobase_router::supervise::STOP_GRACE);
    code
}
