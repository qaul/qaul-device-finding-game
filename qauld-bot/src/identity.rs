//! The key of the bot's qaul account, which signs the reports.
//!
//! qauld can't sign anything for its clients. But the bot runs as the same user
//! on the same machine, so it reads the key from qauld's own configuration.

use std::{fs, path::Path};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::SigningKey;
use serde::Deserialize;

/// The part of qauld's `config.yaml` the bot needs
#[derive(Deserialize)]
struct QauldConfig {
    user_accounts: Vec<UserAccount>,
}

#[derive(Deserialize)]
struct UserAccount {
    id: String,
    /// base64 encoded ed25519 key pair
    keys: String,
}

/// Load the key of the account `user_id`. qauld creates its socket and its
/// `config.yaml` in the same directory.
pub fn load_key(socket: &str, user_id: &str) -> Result<SigningKey> {
    let path = Path::new(socket).with_file_name("config.yaml");
    let text = fs::read_to_string(&path)
        .with_context(|| format!("can't read the configuration of qauld, {}", path.display()))?;
    find_key(&text, user_id)
        .with_context(|| format!("can't get the key of {user_id} from {}", path.display()))
}

fn find_key(yaml: &str, user_id: &str) -> Result<SigningKey> {
    let config: QauldConfig = serde_yaml_ng::from_str(yaml)?;
    let account = config
        .user_accounts
        .iter()
        .find(|account| account.id == user_id)
        .context("there is no such account")?;
    let bytes = STANDARD
        .decode(&account.keys)
        .ok()
        .and_then(|bytes| <[u8; 64]>::try_from(bytes).ok())
        .context("the key is damaged")?;
    let key = SigningKey::from_keypair_bytes(&bytes).context("the key is damaged")?;
    ensure!(
        game_protocol::user_id(&key) == user_id,
        "the key belongs to a different user id"
    );
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_key_of_the_account() {
        let keys = [1, 2].map(|seed| SigningKey::from_bytes(&[seed; 32]));
        let ids = keys.each_ref().map(game_protocol::user_id);
        let yaml = |id: &str, key: &SigningKey| {
            let pair = STANDARD.encode(key.to_keypair_bytes());
            format!("- name: Bot\n  id: {id}\n  keys: {pair}\n  password_hash: null\n")
        };
        let accounts = yaml(&ids[0], &keys[0]) + &yaml(&ids[1], &keys[1]);
        let config = format!("node:\n  initialized: 1\nuser_accounts:\n{accounts}");
        assert_eq!(find_key(&config, &ids[1]).unwrap(), keys[1]);
        assert!(find_key(&config, "somebody").is_err());

        let mismatch = format!("user_accounts:\n{}", yaml(&ids[0], &keys[1]));
        assert!(find_key(&mismatch, &ids[0]).is_err());
    }
}
