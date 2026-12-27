//! Leaderboard configuration file

use std::{collections::HashMap, net::SocketAddr, path::Path, path::PathBuf};

use anyhow::{bail, Context, Result};
use game_protocol::EventKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    listen: SocketAddr,
    database: PathBuf,
    title: String,
    points: Points,
    #[serde(default)]
    bots: Vec<BotEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotEntry {
    user_id: String,
    name: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Points {
    pub welcome_delivered: u32,
    pub code_word_received: u32,
}

impl Points {
    pub fn of(&self, event: EventKind) -> u32 {
        match event {
            EventKind::WelcomeDelivered => self.welcome_delivered,
            EventKind::CodeWordReceived => self.code_word_received,
        }
    }
}

#[derive(Debug)]
pub struct Config {
    pub listen: SocketAddr,
    pub database: PathBuf,
    pub title: String,
    pub points: Points,
    /// The allow list: base58 qaul user id => configured name
    pub bots: HashMap<String, Option<String>>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("can't read configuration {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid configuration {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let file: File = toml::from_str(text)?;
        let mut bots = HashMap::new();
        for bot in file.bots {
            let id = bot.user_id.trim().to_string();
            if game_protocol::parse_user_id(&id).is_none() {
                bail!("{id:?} is not a valid qaul user ID");
            }
            if bots.insert(id, bot.name).is_some() {
                bail!("the user ID {:?} is listed twice", bot.user_id);
            }
        }
        Ok(Self {
            listen: file.listen,
            database: file.database,
            title: file.title,
            points: file.points,
            bots,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_configuration_is_valid() {
        let example = include_str!("../config.example.toml");
        let config = Config::parse(example).unwrap();
        assert_eq!(config.points.of(EventKind::WelcomeDelivered), 1);
        assert_eq!(config.points.of(EventKind::CodeWordReceived), 3);

        let with_bots = |ids: &[&str]| {
            let bots: String = ids
                .iter()
                .map(|id| format!("\n[[bots]]\nuser_id = \"{id}\""))
                .collect();
            Config::parse(&format!("{example}{bots}"))
        };
        let ids = [1, 2].map(|seed| {
            game_protocol::user_id(&ed25519_dalek::SigningKey::from_bytes(&[seed; 32]))
        });
        assert_eq!(with_bots(&[&ids[0], &ids[1]]).unwrap().bots.len(), 2);
        assert!(with_bots(&[&ids[0], &ids[0]]).is_err());
        assert!(with_bots(&["abc"]).is_err());
    }
}
