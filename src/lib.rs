mod args;
mod client;
mod config;
mod daemon;
mod launchd;
mod layout;
mod managed_ssh;
mod proxy;
mod progress;
mod ssh;

use anyhow::Result;
use clap::Parser;

pub use args::{Args, Command};

pub async fn run(args: Args) -> Result<()> {
    client::run(args).await
}

pub async fn run_cli() -> Result<()> {
    run(Args::parse()).await
}
