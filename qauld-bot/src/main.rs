//! # qauld-bot
//!
//! A qaul communication game bot. It controls a running qauld daemon over its
//! socket, welcomes every directly connected user with a code word, and
//! reports to the leaderboard who received it and who sent it back.

mod bot;
mod config;
mod daemon;
mod identity;
mod reporter;
mod state;

use std::{path::PathBuf, time::Duration};

use anyhow::Result;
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
    if !config.messages.welcome.contains("{code_word}")
        && !config.messages.has_code_word(&config.messages.welcome)
    {
        log::warn!("the welcome message doesn't contain the code word");
    }

    let (file, state) = state::StateFile::open(&config.bot.state_dir)?;
    let mut daemon = daemon::Daemon::new(&config.qauld.socket);
    let account = loop {
        match daemon.account().await {
            Ok(account) => break account,
            Err(e) => log::warn!("waiting for qauld at {}: {e:#}", config.qauld.socket),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let user_id = bs58::encode(&account.id).into_string();
    log::info!(
        "connected as {}, user ID for the allow list of the leaderboard: {user_id}",
        account.name
    );
    let key = identity::load_key(&config.qauld.socket, &user_id)?;

    let reporter = reporter::Reporter::new(&config.leaderboard.url, key);
    bot::Bot::new(config, account, daemon, reporter, file, state)
        .run()
        .await
}
