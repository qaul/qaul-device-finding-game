//! Data base of all reported events, and the leaderboard calculated from them

use std::{
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
};

use anyhow::Result;
use game_protocol::{EventKind, Profile, Report};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::{avatar, config::Config};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS bots (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    avatar BLOB,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    avatar BLOB,
    updated_at INTEGER NOT NULL
);
-- every bot can report each event only once per user
CREATE TABLE IF NOT EXISTS events (
    bot TEXT NOT NULL REFERENCES bots (id),
    user TEXT NOT NULL REFERENCES users (id),
    kind TEXT NOT NULL,
    occurred_at INTEGER NOT NULL,
    PRIMARY KEY (bot, user, kind)
);
";

pub struct Store {
    db: Connection,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Avatar {
    /// Path of the picture, if the profile has one
    pub image: Option<String>,
    pub initials: String,
    pub color: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Badge {
    pub name: String,
    pub avatar: Avatar,
    /// The user sent the bot's code word
    pub completed: bool,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub id: String,
    pub rank: usize,
    pub name: String,
    pub avatar: Avatar,
    pub points: u32,
    pub bots: Vec<Badge>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(db: Connection) -> Result<Self> {
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    /// Record a verified report. `now` limits the time stamp of the event, as
    /// a bot's clock may be wrong.
    pub fn record(&mut self, report: &Report, now: u64) -> Result<()> {
        let at = report.occurred_at.min(now) as i64;
        let tx = self.db.transaction()?;
        // Keep the newest profile. Avatars can't be removed in qaul, a
        // missing one means that the bot couldn't get it.
        let (bot, user) = (&report.bot, &report.user);
        tx.execute(
            "INSERT INTO bots (id, name, avatar, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET name = ?2,
                avatar = coalesce(?3, avatar), updated_at = ?4
             WHERE updated_at <= ?4",
            params![bot.id, clean_name(bot), picture(bot), at],
        )?;
        tx.execute(
            "INSERT INTO users (id, name, avatar, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET name = iif(?5, ?2, name),
                avatar = coalesce(?3, avatar), updated_at = ?4
             WHERE updated_at <= ?4",
            params![
                user.id,
                clean_name(user),
                picture(user),
                at,
                !user.name.trim().is_empty()
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO events (bot, user, kind, occurred_at) VALUES (?1, ?2, ?3, ?4)",
            params![bot.id, user.id, report.event.as_str(), at],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn user_avatar(&self, id: &str) -> Result<Option<Vec<u8>>> {
        self.avatar("SELECT avatar FROM users WHERE id = ?1", id)
    }

    pub fn bot_avatar(&self, id: &str) -> Result<Option<Vec<u8>>> {
        self.avatar("SELECT avatar FROM bots WHERE id = ?1", id)
    }

    fn avatar(&self, sql: &str, id: &str) -> Result<Option<Vec<u8>>> {
        let avatar = self.db.query_row(sql, [id], |row| row.get(0)).optional()?;
        Ok(avatar.flatten())
    }

    /// Calculate the leaderboard. Only bots which are on the allow list count,
    /// and bots which met each other are not players.
    pub fn leaderboard(&self, config: &Config) -> Result<Vec<Entry>> {
        let mut bots = HashMap::new();
        let mut query = self.db.prepare("SELECT id, name, avatar FROM bots")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let Some(configured_name) = config.bots.get(&id) else {
                continue;
            };
            let name = configured_name.clone().map_or_else(|| row.get(1), Ok)?;
            let badge = Badge {
                avatar: make_avatar("bots", &id, &name, row.get(2)?),
                name,
                completed: false,
            };
            bots.insert(id, badge);
        }

        struct Score {
            points: u32,
            last_event: i64,
            badges: BTreeMap<String, Badge>,
        }
        let mut scores: HashMap<String, Score> = HashMap::new();
        let mut query = self
            .db
            .prepare("SELECT bot, user, kind, occurred_at FROM events")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let (bot_id, user): (String, String) = (row.get(0)?, row.get(1)?);
            let Some(bot) = bots.get(&bot_id) else {
                continue;
            };
            if config.bots.contains_key(&user) {
                continue;
            }
            let kind = match row.get::<_, String>(2)?.as_str() {
                "welcome_delivered" => EventKind::WelcomeDelivered,
                "code_word_received" => EventKind::CodeWordReceived,
                _ => continue,
            };
            let score = scores.entry(user).or_insert_with(|| Score {
                points: 0,
                last_event: 0,
                badges: BTreeMap::new(),
            });
            score.points += config.points.of(kind);
            score.last_event = score.last_event.max(row.get(3)?);
            let badge = score.badges.entry(bot_id).or_insert_with(|| bot.clone());
            badge.completed |= kind == EventKind::CodeWordReceived;
        }

        // most points first, then whoever reached them first
        let mut scores: Vec<_> = scores.into_iter().collect();
        scores.sort_by(|(id_a, a), (id_b, b)| {
            (b.points.cmp(&a.points))
                .then(a.last_event.cmp(&b.last_event))
                .then(id_a.cmp(id_b))
        });

        let mut query = self
            .db
            .prepare("SELECT name, avatar FROM users WHERE id = ?1")?;
        let mut entries: Vec<Entry> = Vec::with_capacity(scores.len());
        for (id, score) in scores {
            let (name, picture): (String, Option<Vec<u8>>) =
                query.query_row([&id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let rank = match entries.last() {
                Some(previous) if previous.points == score.points => previous.rank,
                _ => entries.len() + 1,
            };
            entries.push(Entry {
                rank,
                avatar: make_avatar("users", &id, &name, picture),
                name,
                points: score.points,
                bots: score.badges.into_values().collect(),
                id,
            });
        }
        Ok(entries)
    }
}

fn make_avatar(kind: &str, id: &str, name: &str, picture: Option<Vec<u8>>) -> Avatar {
    let image = picture.map(|bytes| {
        // changes with the picture, so that browsers can cache it forever
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        format!("/avatars/{kind}/{id}?v={:x}", hasher.finish())
    });
    Avatar {
        image,
        initials: avatar::initials(name),
        color: avatar::color(id),
    }
}

fn picture(profile: &Profile) -> Option<&[u8]> {
    profile
        .avatar
        .as_deref()
        .filter(|bytes| avatar::media_type(bytes).is_some())
}

/// Names are chosen by the users: remove control characters, limit the length
fn clean_name(profile: &Profile) -> String {
    let name: String = profile
        .name
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    match name.trim() {
        // the end of the id, all ids have the same beginning
        "" => {
            let skip = profile.id.chars().count().saturating_sub(6);
            profile.id.chars().skip(skip).collect()
        }
        name => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../config.example.toml");

    /// A valid user id of a bot
    fn bot_id(seed: u8) -> String {
        game_protocol::user_id(&ed25519_dalek::SigningKey::from_bytes(&[seed; 32]))
    }

    fn config(bots: &[u8]) -> Config {
        let bots: String = bots
            .iter()
            .map(|b| format!("\n[[bots]]\nuser_id = \"{}\"", bot_id(*b)))
            .collect();
        Config::parse(&format!("{EXAMPLE}{bots}")).unwrap()
    }

    fn report(event: EventKind, user: &str, bot: u8, occurred_at: u64) -> Report {
        Report {
            event,
            occurred_at,
            user: Profile {
                id: user.into(),
                name: format!("User {user}"),
                avatar: None,
            },
            bot: Profile {
                id: bot_id(bot),
                name: format!("Bot {bot}"),
                avatar: None,
            },
        }
    }

    use EventKind::{CodeWordReceived, WelcomeDelivered};

    #[test]
    fn ranks_users_by_points() {
        let mut store = Store::in_memory();
        for (bot, event, user, at) in [
            (1, WelcomeDelivered, "a", 10),
            (1, WelcomeDelivered, "b", 11),
            (1, CodeWordReceived, "b", 12),
            (1, CodeWordReceived, "b", 13), // repeated report
            (2, WelcomeDelivered, "b", 14),
            (1, WelcomeDelivered, "c", 9),
        ] {
            store.record(&report(event, user, bot, at), 1000).unwrap();
        }
        let board = store.leaderboard(&config(&[1, 2])).unwrap();
        let summary: Vec<_> = board
            .iter()
            .map(|e| (e.id.as_str(), e.rank, e.points, e.bots.len()))
            .collect();
        assert_eq!(summary, [("b", 1, 5, 2), ("c", 2, 1, 1), ("a", 2, 1, 1)]);
        let completed: Vec<_> = board[0]
            .bots
            .iter()
            .map(|b| (b.name.as_str(), b.completed))
            .collect();
        assert!(completed.contains(&("Bot 1", true)) && completed.contains(&("Bot 2", false)));

        // removed from the allow list
        let board = store.leaderboard(&config(&[2])).unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].points, 1);
    }

    #[test]
    fn bots_are_not_players() {
        let mut store = Store::in_memory();
        store
            .record(&report(WelcomeDelivered, &bot_id(2), 1, 1), 10)
            .unwrap();
        store
            .record(&report(WelcomeDelivered, "a", 2, 1), 10)
            .unwrap();
        let board = store.leaderboard(&config(&[1, 2])).unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0].id, "a");
    }

    #[test]
    fn keeps_the_newest_profile() {
        let mut store = Store::in_memory();
        let png = b"\x89PNG....".to_vec();
        let mut newest = report(WelcomeDelivered, "a", 1, 5000); // clock is ahead
        newest.user.name = "New\u{7} name ".into();
        newest.user.avatar = Some(png.clone());
        store.record(&newest, 100).unwrap();
        store
            .record(&report(CodeWordReceived, "a", 1, 50), 101)
            .unwrap();
        let entry = &store.leaderboard(&config(&[1])).unwrap()[0];
        assert_eq!(entry.name, "New name");
        assert!(entry
            .avatar
            .image
            .as_ref()
            .unwrap()
            .starts_with("/avatars/users/a?v="));
        assert_eq!(store.user_avatar("a").unwrap(), Some(png));

        // profile couldn't be read by the bot
        let mut nameless = report(CodeWordReceived, "a", 1, 200);
        nameless.user.name = String::new();
        store.record(&nameless, 200).unwrap();
        let entry = &store.leaderboard(&config(&[1])).unwrap()[0];
        assert_eq!(entry.name, "New name");
        assert!(entry.avatar.image.is_some());
    }
}
