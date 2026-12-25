mod accounts;
mod dashboard;
mod http;
mod ingest;
mod store;
mod tasks;
mod validate;

use std::fmt;

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
struct Error {
    status: u16,
    message: String,
}

impl Error {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

macro_rules! internal_errors {
    ($($ty:ty),+) => {$(
        impl From<$ty> for Error {
            fn from(err: $ty) -> Self {
                Self::new(500, err.to_string())
            }
        }
    )+}
}
internal_errors!(
    rusqlite::Error,
    std::io::Error,
    serde_json::Error,
    openssl::error::ErrorStack
);

impl From<linkscope_notify::Error> for Error {
    fn from(err: linkscope_notify::Error) -> Self {
        Self::new(err.status, err.message)
    }
}

fn check(ok: bool, status: u16, message: impl Into<String>) -> Result<()> {
    if !ok {
        return Err(Error::new(status, message));
    }
    Ok(())
}

use clap::Parser;
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Linkscope dashboard and probe API")]
struct Args {
    #[arg(long, default_value = ".local-state", global = true)]
    state: PathBuf,
    #[arg(long, default_value_t = 4186)]
    port: u16,
    #[arg(long)]
    initial_config: Option<PathBuf>,
    /// HTTPS origin presented to browsers by the reverse proxy.
    #[arg(long)]
    public_origin: Option<String>,
    /// Directory containing the unchanged dashboard and PWA assets.
    #[arg(long, default_value = "dist")]
    dist: PathBuf,
    #[command(subcommand)]
    command: Option<accounts::Command>,
}

fn run() -> Result<()> {
    let args = Args::parse();
    if let Some(command) = args.command {
        let mut db = store::init(&args.state, args.initial_config.as_deref())?;
        return accounts::manage(&mut db, &args.state, command);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .build()?
        .block_on(http::serve(args))
}
fn main() {
    if let Err(e) = run() {
        eprintln!("Startup failed. {e}");
        std::process::exit(1);
    }
}
