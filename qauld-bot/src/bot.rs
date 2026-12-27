//! The game: welcomes new users and waits for the code word

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use game_protocol::{EventKind, Profile, Report};
use qaul_proto::{qaul_rpc_subscribe::ChatMessageEvent, qaul_rpc_users::ConnectionModule};
use tokio::{sync::mpsc, task::JoinHandle, time::MissedTickBehavior};

use crate::{
    config::{Config, Transport},
    daemon::{self, Account, ChatMessage, Daemon, Incoming, UserEntry},
    reporter::{Outcome, Reporter},
    state::{Player, State, StateFile},
};

/// Send the welcome message again, when qauld didn't take it in this time.
const RESEND_AFTER: Duration = Duration::from_secs(30);
/// A fresh welcome message is checked on every poll during this time ...
const EAGER_PERIOD: Duration = Duration::from_secs(120);
/// ... and in this interval afterwards.
const LAZY_INTERVAL: Duration = Duration::from_secs(60);
/// Pause for a user whose conversation can't be read.
const FAILURE_INTERVAL: Duration = Duration::from_secs(600);
const MAX_CHECKS_PER_POLL: usize = 25;
const MAX_REPORT_BACKOFF: Duration = Duration::from_secs(300);

pub struct Bot {
    config: Config,
    daemon: Daemon,
    account: Account,
    state: State,
    file: StateFile,
    /// When to look for the confirmation of a user's welcome message
    next_check: HashMap<String, Instant>,
    reporter: Arc<Reporter>,
    sending: Option<JoinHandle<Outcome>>,
    report_backoff: Duration,
    next_report: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum Reply {
    Correct,
    Wrong,
    Ignore,
}

impl Bot {
    pub fn new(
        config: Config,
        account: Account,
        daemon: Daemon,
        reporter: Reporter,
        file: StateFile,
        state: State,
    ) -> Self {
        Self {
            config,
            daemon,
            account,
            state,
            file,
            next_check: HashMap::new(),
            reporter: Arc::new(reporter),
            sending: None,
            report_backoff: Duration::ZERO,
            next_report: Instant::now(),
        }
    }

    /// Run the bot. Only returns when the memory can't be written, without it
    /// the bot would welcome everybody again after a restart, or when qauld has
    /// a different user account.
    pub async fn run(mut self) -> Result<()> {
        let (tx, mut incoming) = mpsc::channel(100);
        tokio::spawn(daemon::forward_messages(
            self.config.qauld.socket.clone(),
            tx,
        ));

        let mut poll = tokio::time::interval(Duration::from_secs(self.config.bot.poll_interval));
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut report = tokio::time::interval(Duration::from_secs(1));
        report.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            let result = tokio::select! {
                Some(incoming) = incoming.recv() => match incoming {
                    Incoming::Subscribed => self.catch_up().await,
                    Incoming::Message(message) => self.on_event(message).await,
                },
                _ = poll.tick() => self.poll().await,
                _ = report.tick() => {
                    self.deliver_reports().await?;
                    Ok(())
                }
            };
            if let Err(e) = result {
                if e.is::<Fatal>() {
                    return Err(e);
                }
                log::warn!("{e:#}");
            }
        }
    }

    fn save(&self) -> Result<()> {
        self.file
            .save(&self.state)
            .map_err(|e| Fatal(format!("{e:#}")).into())
    }

    async fn poll(&mut self) -> Result<()> {
        // the name may change while the bot is running
        let account = self.daemon.account().await?;
        if account.id != self.account.id {
            // a restart loads the key of the new account
            return Err(Fatal("the user account of qauld was replaced".into()).into());
        }
        self.account = account;

        for user in self.daemon.online_users(&self.account).await? {
            let id = bs58::encode(&user.id).into_string();
            if !self.state.users.contains_key(&id) && self.is_candidate(&user, &id) {
                self.welcome(&user, id).await?;
            }
        }
        self.check_deliveries().await
    }

    fn is_candidate(&self, user: &UserEntry, id: &str) -> bool {
        user.id != self.account.id
            && !user.blocked
            && !self
                .config
                .bot
                .ignore_users
                .iter()
                .any(|ignored| ignored == id)
            && is_directly_connected(user, &self.config.bot.transports)
    }

    async fn welcome(&mut self, user: &UserEntry, id: String) -> Result<()> {
        log::info!("new user {} ({id}), sending welcome message", user.name);
        let messages = &self.config.messages;
        let welcome = messages.render(&messages.welcome, &user.name, &self.account.name);
        self.daemon
            .send_message(&self.account, &user.id, &welcome)
            .await?;
        let player = Player {
            welcome,
            welcome_sent_at: now_ms(),
            ..Default::default()
        };
        self.state.users.insert(id, player);
        self.save()
    }

    /// Look for the confirmations of the welcome messages
    async fn check_deliveries(&mut self) -> Result<()> {
        let now = Instant::now();
        let mut due: Vec<(Option<Instant>, String)> = self
            .state
            .users
            .iter()
            .filter(|(_, player)| !player.delivered)
            .map(|(id, _)| (self.next_check.get(id).copied(), id.clone()))
            .filter(|(at, _)| at.is_none_or(|at| at <= now))
            .collect();
        // those waiting for the longest time first
        due.sort();
        for (_, id) in due.into_iter().take(MAX_CHECKS_PER_POLL) {
            self.check_delivery(&id).await?;
        }
        Ok(())
    }

    async fn check_delivery(&mut self, id: &str) -> Result<()> {
        let Some(messages) = self.conversation(id).await? else {
            return Ok(());
        };
        let player = &self.state.users[id];
        let age = Duration::from_millis(now_ms().saturating_sub(player.welcome_sent_at));

        match find_welcome(&messages, &self.account.id, player) {
            Some(index) if daemon::is_confirmed(&messages[index]) => {
                self.next_check.remove(id);
                let report = self.report(EventKind::WelcomeDelivered, id).await?;
                log::info!("welcome message to {} was delivered", report.user.name);
                self.state.users.get_mut(id).expect("known user").delivered = true;
                self.state.outbox.push(report);
                return self.save();
            }
            None if age > RESEND_AFTER => {
                log::warn!("qauld didn't send the welcome message to {id}, trying again");
                let welcome = player.welcome.clone();
                self.daemon
                    .send_message(&self.account, &decode_id(id)?, &welcome)
                    .await?;
                self.state
                    .users
                    .get_mut(id)
                    .expect("known user")
                    .welcome_sent_at = now_ms();
                self.save()?;
            }
            // qauld takes care of retransmitting an unconfirmed message
            _ => {}
        }
        let pause = if age < EAGER_PERIOD {
            Duration::ZERO
        } else {
            LAZY_INTERVAL
        };
        self.next_check
            .insert(id.to_string(), Instant::now() + pause);
        Ok(())
    }

    /// Read the private chat with a user.
    ///
    /// Returns `None` if only this conversation can't be read, e.g. because it
    /// is above the 64 KiB qauld can transfer.
    async fn conversation(&mut self, id: &str) -> Result<Option<Vec<ChatMessage>>> {
        match self
            .daemon
            .conversation(&self.account, &decode_id(id)?)
            .await
        {
            Ok(messages) => Ok(Some(messages)),
            Err(e) => {
                // fails too, if the problem is the daemon
                self.daemon.account().await?;
                log::warn!("can't read the conversation with {id}: {e:#}");
                self.next_check
                    .insert(id.to_string(), Instant::now() + FAILURE_INTERVAL);
                Ok(None)
            }
        }
    }

    /// Handle the messages which arrived while the bot wasn't listening
    async fn catch_up(&mut self) -> Result<()> {
        log::info!("listening for messages");
        let waiting: Vec<String> = self
            .state
            .users
            .iter()
            .filter(|(_, player)| !player.completed)
            .map(|(id, _)| id.clone())
            .collect();
        for id in waiting {
            let Some(messages) = self.conversation(&id).await? else {
                continue;
            };
            let Some(welcome) = find_welcome(&messages, &self.account.id, &self.state.users[&id])
            else {
                continue;
            };
            let user_id = decode_id(&id)?;
            for message in &messages[welcome + 1..] {
                if message.sender_id != user_id {
                    continue;
                }
                if let Some(text) = daemon::message_text(message) {
                    self.on_message(&id, &message.message_id, &text).await?;
                }
            }
        }
        Ok(())
    }

    async fn on_event(&mut self, event: ChatMessageEvent) -> Result<()> {
        // only private messages to the bot's account
        if event.receiver_id != self.account.id
            || event.group_id != daemon::direct_group_id(&self.account.id, &event.sender_id)?
        {
            return Ok(());
        }
        let id = bs58::encode(&event.sender_id).into_string();
        self.on_message(&id, &event.message_id, &event.content)
            .await
    }

    /// Handle a private message to the bot
    async fn on_message(&mut self, id: &str, message_id: &[u8], text: &str) -> Result<()> {
        let message_id = hex::encode(message_id);
        let Some(player) = self.state.users.get(id) else {
            log::debug!("ignoring message of {id}, who wasn't welcomed yet");
            return Ok(());
        };
        if player.completed || player.handled.contains(&message_id) {
            return Ok(());
        }

        let messages = &self.config.messages;
        let correct = messages.has_code_word(text);
        let reply = choose_reply(player, correct, self.config.bot.max_wrong_replies);
        match reply {
            Reply::Correct => {
                let report = self.report(EventKind::CodeWordReceived, id).await?;
                log::info!("{} sent the code word", report.user.name);
                let messages = &self.config.messages;
                let success =
                    messages.render(&messages.success, &report.user.name, &self.account.name);
                self.daemon
                    .send_message(&self.account, &decode_id(id)?, &success)
                    .await?;
                self.state.outbox.push(report);
                let player = self.state.users.get_mut(id).expect("known user");
                player.completed = true;
                player.handled.clear();
            }
            Reply::Wrong => {
                let user = self.profile(id).await?;
                let messages = &self.config.messages;
                let wrong =
                    messages.render(&messages.wrong_code_word, &user.name, &self.account.name);
                self.daemon
                    .send_message(&self.account, &decode_id(id)?, &wrong)
                    .await?;
                let player = self.state.users.get_mut(id).expect("known user");
                player.wrong_replies += 1;
                player.handled.push(message_id);
            }
            // Not worth remembering, it would be ignored again.
            Reply::Ignore => return Ok(()),
        }
        self.save()
    }

    /// The current profile of a user. Falls back to the bare id when qauld
    /// can't transfer it.
    async fn profile(&mut self, id: &str) -> Result<Profile> {
        match self.daemon.user(&self.account, &decode_id(id)?).await {
            Ok(user) => Ok(Profile {
                id: id.to_string(),
                name: user.name,
                avatar: Some(user.avatar).filter(|avatar| !avatar.is_empty()),
            }),
            Err(e) => {
                self.daemon.account().await?;
                log::warn!("can't read the profile of {id}: {e:#}");
                Ok(Profile {
                    id: id.to_string(),
                    name: String::new(),
                    avatar: None,
                })
            }
        }
    }

    async fn report(&mut self, event: EventKind, user_id: &str) -> Result<Report> {
        let bot_id = bs58::encode(&self.account.id).into_string();
        let mut bot = self.profile(&bot_id).await?;
        bot.name = self.account.name.clone();
        let user = self.profile(user_id).await?;
        Ok(Report {
            event,
            occurred_at: now_ms(),
            user,
            bot,
        })
    }

    /// Send the oldest report to the leaderboard, without blocking the game
    async fn deliver_reports(&mut self) -> Result<()> {
        if let Some(sending) = self.sending.take() {
            if !sending.is_finished() {
                self.sending = Some(sending);
                return Ok(());
            }
            let outcome = sending
                .await
                .unwrap_or_else(|e| Outcome::Retry(e.to_string()));
            match outcome {
                Outcome::Accepted | Outcome::Refused(_) => {
                    if let Outcome::Refused(reason) = outcome {
                        log::error!("the leaderboard refused a report, dropping it: {reason}");
                    }
                    self.report_backoff = Duration::ZERO;
                    self.state.outbox.remove(0);
                    self.save()?;
                }
                Outcome::Retry(reason) => {
                    self.report_backoff =
                        (self.report_backoff * 2).clamp(Duration::from_secs(5), MAX_REPORT_BACKOFF);
                    self.next_report = Instant::now() + self.report_backoff;
                    log::warn!(
                        "{} report(s) waiting, next attempt in {:?}: {reason}",
                        self.state.outbox.len(),
                        self.report_backoff
                    );
                }
            }
        }
        if Instant::now() >= self.next_report {
            if let Some(report) = self.state.outbox.first().cloned() {
                let reporter = self.reporter.clone();
                self.sending = Some(tokio::task::spawn_blocking(move || reporter.send(&report)));
            }
        }
        Ok(())
    }
}

/// An error which stops the bot
#[derive(Debug)]
struct Fatal(String);

impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fatal {}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn decode_id(id: &str) -> Result<Vec<u8>> {
    Ok(bs58::decode(id).into_vec()?)
}

/// A user on a neighbouring node has a hop count of 1. Users on the bot's own
/// node have 0, and users reached via other nodes have more.
fn is_directly_connected(user: &UserEntry, transports: &[Transport]) -> bool {
    user.connections.iter().any(|connection| {
        let transport = match connection.module() {
            ConnectionModule::Lan => Transport::Lan,
            ConnectionModule::Ble => Transport::Ble,
            ConnectionModule::Internet => Transport::Internet,
            ConnectionModule::None | ConnectionModule::Local => return false,
        };
        connection.hop_count == 1 && transports.contains(&transport)
    })
}

/// Position of the welcome message in the conversation
fn find_welcome(messages: &[ChatMessage], bot_id: &[u8], player: &Player) -> Option<usize> {
    messages.iter().position(|message| {
        message.sender_id == bot_id
            && daemon::message_text(message).as_deref() == Some(player.welcome.as_str())
    })
}

fn choose_reply(player: &Player, correct: bool, max_wrong_replies: u32) -> Reply {
    if correct {
        Reply::Correct
    } else if player.wrong_replies < max_wrong_replies {
        Reply::Wrong
    } else {
        Reply::Ignore
    }
}

#[cfg(test)]
mod tests {
    use prost::Message as _;
    use qaul_proto::{
        qaul_rpc_chat::{chat_content_message, ChatContent, ChatContentMessage, MessageStatus},
        qaul_rpc_users::RoutingTableConnection,
    };

    use super::*;

    fn user(module: ConnectionModule, hop_count: u32) -> UserEntry {
        UserEntry {
            connections: vec![RoutingTableConnection {
                module: module.into(),
                hop_count,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn only_neighbours_are_directly_connected() {
        let transports = [Transport::Lan, Transport::Ble];
        assert!(is_directly_connected(
            &user(ConnectionModule::Lan, 1),
            &transports
        ));
        assert!(is_directly_connected(
            &user(ConnectionModule::Ble, 1),
            &transports
        ));
        assert!(!is_directly_connected(
            &user(ConnectionModule::Lan, 2),
            &transports
        ));
        assert!(!is_directly_connected(
            &user(ConnectionModule::Internet, 1),
            &transports
        ));
        assert!(!is_directly_connected(
            &user(ConnectionModule::Local, 0),
            &transports
        ));
        assert!(!is_directly_connected(&UserEntry::default(), &transports));
    }

    fn message(sender: &[u8], text: &str, status: MessageStatus) -> ChatMessage {
        let content = ChatContentMessage {
            message: Some(chat_content_message::Message::ChatContent(ChatContent {
                text: text.into(),
            })),
        };
        ChatMessage {
            sender_id: sender.to_vec(),
            content: content.encode_to_vec(),
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_the_confirmed_welcome_message() {
        let player = Player {
            welcome: "hi".into(),
            ..Default::default()
        };
        let messages = [
            message(b"user", "hi", MessageStatus::Received),
            message(b"bot", "hi", MessageStatus::Confirmed),
        ];
        assert_eq!(find_welcome(&messages, b"bot", &player), Some(1));
        assert!(daemon::is_confirmed(&messages[1]));
        assert!(!daemon::is_confirmed(&messages[0]));
        assert!(!daemon::is_confirmed(&message(
            b"bot",
            "hi",
            MessageStatus::Sending
        )));
        assert_eq!(find_welcome(&messages[..1], b"bot", &player), None);
    }

    #[test]
    fn stops_answering_wrong_code_words() {
        let mut player = Player {
            wrong_replies: 1,
            ..Default::default()
        };
        assert_eq!(choose_reply(&player, false, 2), Reply::Wrong);
        player.wrong_replies = 2;
        assert_eq!(choose_reply(&player, false, 2), Reply::Ignore);
        assert_eq!(choose_reply(&player, true, 2), Reply::Correct);
    }
}
