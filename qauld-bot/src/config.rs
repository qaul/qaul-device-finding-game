//! Bot configuration file

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub messages: Messages,
    pub qauld: Qauld,
    pub leaderboard: Leaderboard,
    #[serde(default)]
    pub bot: Bot,
}

/// Everything the bot says.
///
/// The texts can contain the placeholders `{user}`, `{bot}` and `{code_word}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Messages {
    pub code_word: String,
    pub welcome: String,
    pub success: String,
    pub wrong_code_word: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Qauld {
    /// Path to the `qauld.sock` of the running daemon. The `config.yaml` with
    /// the key of the bot's account is expected next to it.
    pub socket: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Leaderboard {
    /// Base URL of the leaderboard
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Lan,
    Ble,
    Internet,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Bot {
    /// Directory for the bot's memory
    pub state_dir: PathBuf,
    /// Seconds between two checks for new users and message confirmations
    pub poll_interval: u64,
    /// Transports on which a direct neighbour counts as "directly connected"
    pub transports: Vec<Transport>,
    /// Stop answering a user after this many wrong code words. The correct
    /// code word is still accepted. Prevents endless loops between two bots.
    pub max_wrong_replies: u32,
    /// qaul user ids (base58) which are never contacted, e.g. the other bots
    pub ignore_users: Vec<String>,
}

impl Default for Bot {
    fn default() -> Self {
        Self {
            state_dir: PathBuf::from("state"),
            poll_interval: 5,
            transports: vec![Transport::Lan, Transport::Ble],
            max_wrong_replies: 20,
            ignore_users: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("can't read configuration {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid configuration {}", path.display()))
    }

    fn parse(text: &str) -> Result<Self> {
        let mut config: Config = toml::from_str(text)?;
        let messages = &mut config.messages;
        messages.code_word = messages.code_word.trim().to_string();
        ensure!(
            !messages.code_word.is_empty(),
            "messages.code_word is empty"
        );
        for (name, text) in [
            ("welcome", &messages.welcome),
            ("success", &messages.success),
            ("wrong_code_word", &messages.wrong_code_word),
        ] {
            ensure!(!text.trim().is_empty(), "messages.{name} is empty");
        }
        let url = &config.leaderboard.url;
        ensure!(
            url.starts_with("http://") || url.starts_with("https://"),
            "leaderboard.url must start with http:// or https://"
        );
        ensure!(
            config.bot.poll_interval > 0,
            "bot.poll_interval must be at least 1"
        );
        Ok(config)
    }
}

impl Messages {
    /// Fill in the placeholders in a single pass, so that a user name
    /// containing a placeholder is not expanded itself.
    pub fn render(&self, template: &str, user: &str, bot: &str) -> String {
        let placeholders = [
            ("{user}", user),
            ("{bot}", bot),
            ("{code_word}", self.code_word.as_str()),
        ];
        let mut out = String::new();
        let mut rest = template;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            match placeholders.iter().find(|(key, _)| rest.starts_with(key)) {
                Some((key, value)) => {
                    out.push_str(value);
                    rest = &rest[key.len()..];
                }
                None => {
                    out.push('{');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out.trim().to_string()
    }

    /// Whether a message contains the code word, ignoring upper / lower case.
    pub fn has_code_word(&self, text: &str) -> bool {
        text.to_lowercase().contains(&self.code_word.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_configuration_is_valid() {
        let config = Config::parse(include_str!("../config.example.toml")).unwrap();
        assert!(config.messages.welcome.contains("{code_word}"));
    }

    #[test]
    fn rejects_empty_code_word() {
        let text = include_str!("../config.example.toml");
        let line = text.lines().find(|l| l.starts_with("code_word")).unwrap();
        assert!(Config::parse(&text.replace(line, "code_word = \" \"")).is_err());
    }

    fn messages() -> Messages {
        Messages {
            code_word: "Über Mesh".into(),
            welcome: String::new(),
            success: String::new(),
            wrong_code_word: String::new(),
        }
    }

    #[test]
    fn renders_placeholders_once() {
        assert_eq!(
            messages().render(
                "Hi {user}, {what} I'm {bot}: {code_word}\n",
                "{code_word}",
                "B"
            ),
            "Hi {code_word}, {what} I'm B: Über Mesh"
        );
    }

    #[test]
    fn finds_code_word_in_message() {
        assert!(messages().has_code_word("it's über mesh!"));
        assert!(!messages().has_code_word("uber mesh"));
    }
}
