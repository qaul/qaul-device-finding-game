//! Delivers signed reports to the leaderboard

use std::time::Duration;

use anyhow::Result;
use ed25519_dalek::SigningKey;
use game_protocol::{Report, REPORT_PATH, SIGNATURE_HEADER};

pub struct Reporter {
    agent: ureq::Agent,
    url: String,
    key: SigningKey,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    /// The report itself is faulty, it will never be accepted.
    Refused(String),
    /// Temporary problem, or the bot is not on the allow list (yet).
    Retry(String),
}

impl Reporter {
    pub fn new(base_url: &str, key: SigningKey) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            url: format!("{}{REPORT_PATH}", base_url.trim_end_matches('/')),
            key,
        }
    }

    /// Send a report. Blocks until the leaderboard answered.
    pub fn send(&self, report: &Report) -> Outcome {
        if report.bot.id != game_protocol::user_id(&self.key) {
            // the qaul account of the bot was replaced
            return Outcome::Refused("it belongs to another bot account".into());
        }
        match self.post(report) {
            Ok((200..=299, _)) => Outcome::Accepted,
            Ok((status @ (400 | 413 | 422), text)) => {
                Outcome::Refused(format!("HTTP {status}: {text}"))
            }
            Ok((status, text)) => Outcome::Retry(format!("HTTP {status}: {text}")),
            Err(e) => Outcome::Retry(e.to_string()),
        }
    }

    fn post(&self, report: &Report) -> Result<(u16, String)> {
        let body = serde_json::to_vec(report)?;
        let mut response = self
            .agent
            .post(&self.url)
            .header("content-type", "application/json")
            .header(SIGNATURE_HEADER, game_protocol::sign(&self.key, &body))
            .send(&body[..])?;
        let text = response.body_mut().read_to_string().unwrap_or_default();
        Ok((response.status().as_u16(), text.chars().take(200).collect()))
    }
}
