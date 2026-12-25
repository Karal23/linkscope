mod control;
mod host;
mod measure;
mod schedule;
mod simulate;

use anyhow::Result;
use clap::Parser;
use serde_json::Value;
use std::{fs, path::PathBuf, thread, time::Duration};

#[derive(Parser)]
#[command(about = "Linkscope Linux 探针")]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:4186")]
    url: String,
    #[arg(long, required_unless_present = "simulate")]
    id: Option<String>,
    #[arg(long, required_unless_present = "simulate")]
    token_file: Option<PathBuf>,
    #[arg(long)]
    nic: Option<String>,
    #[arg(long)]
    checks: Option<PathBuf>,
    #[arg(long)]
    once: bool,
    /// 仅为本地预览生成合成数据，不执行网络测量
    #[arg(long, requires = "tokens", conflicts_with_all = ["id", "token_file", "nic", "checks"])]
    simulate: bool,
    #[arg(long, requires = "simulate")]
    tokens: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(tokens) = args.tokens {
        return simulate::run(&args.url, &tokens, args.once);
    }
    let id = args.id.unwrap();
    let token = fs::read_to_string(args.token_file.unwrap())?;
    let checks = match args.checks {
        Some(path) => serde_json::from_slice(&fs::read(path)?)?,
        None => Value::Null,
    };
    let mut panel = control::Panel::new(&args.url, &id, token.trim())?;
    let host = if id == "client" {
        None
    } else {
        let host = host::LinuxHost::new(args.nic)?;
        thread::sleep(Duration::from_millis(200));
        Some(host)
    };
    schedule::collect(&mut panel, host, checks, args.once)
}
