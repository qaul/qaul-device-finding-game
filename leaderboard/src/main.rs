//! # Leaderboard
//!
//! Receives the signed event reports of the qaul bots, and serves a web page
//! which shows the players in the order of their points.

mod avatar;
mod config;
mod store;
mod web;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;

#[derive(Parser)]
#[command(version, about)]
struct Arguments {
    /// Configuration file
    #[arg(short, long, default_value = "config.toml")]
    config: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let config = config::Config::load(&Arguments::parse().config)?;
    if config.bots.is_empty() {
        log::warn!("the allow list is empty, no bot can report events");
    }
    let store = store::Store::open(&config.database)
        .with_context(|| format!("can't open data base {}", config.database.display()))?;
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("can't listen on {}", config.listen))?;
    log::info!(
        "leaderboard on http://{} with {} bot(s)",
        config.listen,
        config.bots.len()
    );
    axum::serve(listener, web::router(web::App::new(config, store)?)).await?;
    Ok(())
}
