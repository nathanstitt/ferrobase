//! The arguments of `ferrobase remote` (spec 2a). [`crate::usage::parse`] reads them; the binary gives the arguments
//! after `remote` unchanged, so this crate writes its own usage errors.

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Use an app server over the network as a user. stdout holds the result only; --json gives exactly one JSON document,
/// also for an error: {"error": {code, message, hint, status, requestId}}. Exit 0: success. 1: a failure. 2: a usage
/// error. 3: a decision flag is needed. 4: not signed in. 5: not allowed. 6: not found. 7: refused. 8: not available,
/// try again later. 9: the result is not known.
#[derive(Debug, Parser)]
#[command(name = "ferrobase remote", bin_name = "ferrobase remote", version)]
pub struct RemoteCli {
    /// The options of each remote command.
    #[command(flatten)]
    pub global: GlobalArgs,
    /// The command.
    #[command(subcommand)]
    pub command: RemoteCommand,
}

/// The options of each remote command.
#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// The stored context to use. The client then ignores FERROBASE_REMOTE_TOKEN.
    #[arg(long, global = true, value_name = "NAME")]
    pub context: Option<String>,
    /// Print exactly one JSON document on stdout, also for an error.
    #[arg(long, global = true)]
    pub json: bool,
    /// Print a stream of JSON lines (`record list --all` only). The last line is {"end":…} or {"error":…}.
    #[arg(long, global = true)]
    pub ndjson: bool,
    /// Print a line on stderr for each request (method, path, status, request id). Never a credential.
    #[arg(long, global = true)]
    pub verbose: bool,
    /// Where the credential is stored: the keychain of the system, or a file with mode 0600.
    #[arg(long, global = true, value_enum, value_name = "STORE")]
    pub token_store: Option<TokenStore>,
}

/// The value of `--token-store`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TokenStore {
    /// The keychain of the system (macOS Keychain, Secret Service on Linux).
    Keychain,
    /// One file for each context, mode 0600, in the configuration directory.
    File,
}

/// A remote command.
#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    /// Sign in to a server and store the credential of a context.
    Login(LoginArgs),
    /// Show the context, the server, the user, the scopes and the end date of the credential.
    Status,
    /// List, choose or remove stored contexts.
    Context {
        /// The context command.
        #[command(subcommand)]
        command: ContextCommand,
    },
    /// Sign out of the context: revoke the credential that `login` made, and delete the local copy.
    Logout(LogoutArgs),
    /// Read and write records.
    Record {
        /// The record command.
        #[command(subcommand)]
        command: RecordCommand,
    },
    /// Call a function of server code (`<package>.<name>`). A call is never sent again.
    Call(CallArgs),
    /// Send a request to a route of a package.
    Route(RouteArgs),
    /// Upload or download a file.
    File {
        /// The file command.
        #[command(subcommand)]
        command: FileCommand,
    },
}

/// The arguments of `login`.
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// The URL of the server (https, or http to a loopback address). With no --url, the URL of the stored context.
    #[arg(long)]
    pub url: Option<String>,
    /// Read an API token from stdin.
    #[arg(long, conflicts_with_all = ["email", "password_stdin"])]
    pub token_stdin: bool,
    /// Sign in with this email and a password from stdin.
    #[arg(long, requires = "password_stdin")]
    pub email: Option<String>,
    /// Read the password from stdin.
    #[arg(long, requires = "email")]
    pub password_stdin: bool,
    /// Read the code of the second factor from the next line of stdin.
    #[arg(long, requires = "password_stdin")]
    pub mfa_code_stdin: bool,
    /// Make a token with the scope `read` only (with a password).
    #[arg(long, requires = "password_stdin")]
    pub read_only: bool,
    /// Add the scope `admin` to the new token (with a password; the user must be a superuser).
    #[arg(long, requires = "password_stdin")]
    pub admin: bool,
}

/// The arguments of `logout`.
#[derive(Debug, Args)]
pub struct LogoutArgs {
    /// Revoke also a token that `login --token-stdin` stored.
    #[arg(long, conflicts_with = "local_only")]
    pub revoke: bool,
    /// Delete the local copy with no revoke. The token stays valid until its end date.
    #[arg(long)]
    pub local_only: bool,
}

/// A context command.
#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    /// List the stored contexts.
    List,
    /// Make a context the current context.
    Use {
        /// The name of the context.
        name: String,
    },
    /// Sign out of a context and remove it.
    Remove {
        /// The name of the context.
        name: String,
    },
}

/// A record command. An address is `<package>/<collection>`, or the name of a core collection.
#[derive(Debug, Subcommand)]
pub enum RecordCommand {
    /// List the records of a collection, one page at a time. Pages are not one snapshot: a row whose order value
    /// changes between two pages can appear two times or not at all.
    List(ListArgs),
    /// Get one record.
    Get {
        /// The collection.
        address: String,
        /// The id of the record.
        id: String,
    },
    /// Create a record. The client makes its id when --data has none. The record of the answer is read after the commit,
    /// so it can show a later write of another user.
    Create {
        /// The collection.
        address: String,
        /// The fields: JSON text, `@file`, or `@-` for stdin.
        #[arg(long)]
        data: String,
        /// The write options.
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Update fields of a record. The record of the answer is read after the commit, so it can show a later write of
    /// another user.
    Update {
        /// The collection.
        address: String,
        /// The id of the record.
        id: String,
        /// The fields to change: JSON text, `@file`, or `@-` for stdin.
        #[arg(long)]
        data: String,
        /// The write options.
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Delete a record. It needs --yes.
    Delete {
        /// The collection.
        address: String,
        /// The id of the record.
        id: String,
        /// Delete with no other check.
        #[arg(long)]
        yes: bool,
        /// The write options.
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Write a list of ops in one transaction. Each insert needs its `id`. The records of the answer are read after the
    /// commit, so they can show a later write of another user.
    Batch {
        /// The ops, one JSON op on each line: text, `@file`, or `@-` for stdin.
        #[arg(long)]
        data: String,
        /// The write options.
        #[command(flatten)]
        write: WriteArgs,
    },
}

/// The arguments of `record list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// The collection.
    pub address: String,
    /// The filter, in the JSON form of a sync subscription.
    #[arg(long = "where", value_name = "JSON")]
    pub filter: Option<String>,
    /// An order term: a field, with `-` before it for a descending order. At most 3.
    #[arg(long, value_name = "FIELD")]
    pub order: Vec<String>,
    /// The number of records of a page (1 to 1000).
    #[arg(long)]
    pub limit: Option<u32>,
    /// Start after the page that gave this `nextCursor`. Give the same --where and --order as that page.
    #[arg(long, conflicts_with = "all")]
    pub cursor: Option<String>,
    /// Give only `id` and these fields of each record, such as `title,done`.
    #[arg(long, value_name = "FIELDS", value_delimiter = ',')]
    pub fields: Vec<String>,
    /// Read each page, and write each record as a line {"record":…}; the last line is {"end":…} or {"error":…}.
    #[arg(long)]
    pub all: bool,
}

/// The options of a record write.
#[derive(Debug, Args)]
pub struct WriteArgs {
    /// The idempotency key: send the same write again after a crash with the key of the first try.
    #[arg(long, value_name = "KEY", conflicts_with = "dry_run")]
    pub idempotency_key: Option<String>,
    /// Do each step of the write, then roll back. A dry run has no key.
    #[arg(long)]
    pub dry_run: bool,
}

/// The arguments of `call`.
#[derive(Debug, Args)]
pub struct CallArgs {
    /// The function: `<package>.<name>`.
    pub name: String,
    /// The arguments: JSON text, `@file`, or `@-` for stdin.
    #[arg(long)]
    pub data: Option<String>,
}

/// The arguments of `route`.
#[derive(Debug, Args)]
pub struct RouteArgs {
    /// The HTTP method.
    pub method: String,
    /// The path below the origin of the context, such as `/api/notes/export`.
    pub path: String,
    /// The body: text, `@file` (sent as a stream), or `@-` for stdin.
    #[arg(long)]
    pub body: Option<String>,
    /// The type of the body.
    #[arg(long)]
    pub content_type: Option<String>,
    /// Write the answer body to this file, or `-` for stdout (not with --json).
    #[arg(long)]
    pub output: Option<String>,
    /// Replace the file of --output when it exists.
    #[arg(long, requires = "output")]
    pub force: bool,
}

/// A file command.
#[derive(Debug, Subcommand)]
pub enum FileCommand {
    /// Upload a file. A file upload is never sent again.
    Upload {
        /// The file.
        path: String,
        /// The name of the file on the server. Default: the name of the file.
        #[arg(long)]
        name: Option<String>,
    },
    /// Download a file. With no --output, the file goes to the current directory with the name that the server gives,
    /// with each path part removed and a `_` before a name that starts with `.`; a file that exists is never replaced.
    Download {
        /// The id of the file.
        id: String,
        /// The target file, or `-` for stdout (not with --json).
        #[arg(long)]
        output: Option<String>,
        /// Replace the file of --output when it exists (only with --output).
        #[arg(long)]
        force: bool,
    },
}
