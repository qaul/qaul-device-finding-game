//! The bot's persistent memory: known users and unsent reports

use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use game_protocol::Report;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// Everybody the bot has welcomed, by base58 user id
    pub users: BTreeMap<String, Player>,
    /// Reports the leaderboard didn't accept yet, oldest first
    pub outbox: Vec<Report>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Player {
    /// The welcome message as it was sent
    pub welcome: String,
    /// When the welcome message was last handed to qauld, in ms since the epoch
    pub welcome_sent_at: u64,
    /// The user's qaul app confirmed the welcome message
    pub delivered: bool,
    /// The user sent the correct code word
    pub completed: bool,
    pub wrong_replies: u32,
    /// Hex ids of the messages which were already handled.
    /// Emptied on completion, as no message is handled afterwards.
    pub handled: Vec<String>,
}

pub struct StateFile {
    path: PathBuf,
}

impl StateFile {
    pub fn open(dir: &Path) -> Result<(Self, State)> {
        fs::create_dir_all(dir).with_context(|| format!("can't create {}", dir.display()))?;
        let path = dir.join("state.json");
        let state = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is damaged", path.display()))?,
            Err(e) if e.kind() == ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e).with_context(|| format!("can't read {}", path.display())),
        };
        Ok((Self { path }, state))
    }

    pub fn save(&self, state: &State) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec(state)?)
    }
}

/// Replace a file atomically, so that it survives a power cut of the
/// raspberry pi. It is only accessible by the current user.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        // a left over file could have the wrong permissions
        match fs::remove_file(&temporary) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    };
    write().with_context(|| format!("can't write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("qauld-bot-test-{}", uuid::Uuid::new_v4()));
        let (file, mut state) = StateFile::open(&dir).unwrap();
        assert!(state.users.is_empty());
        state.users.insert(
            "id".into(),
            Player {
                delivered: true,
                ..Default::default()
            },
        );
        file.save(&state).unwrap();
        file.save(&state).unwrap();
        let (_, loaded) = StateFile::open(&dir).unwrap();
        assert_eq!(loaded.users, state.users);
        fs::remove_dir_all(dir).unwrap();
    }
}
