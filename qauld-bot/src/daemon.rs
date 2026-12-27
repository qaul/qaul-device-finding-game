//! RPC client for the qauld daemon, built on the library used by qauld-ctl.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures::{SinkExt, StreamExt};
use prost::Message as _;
use qaul_proto::{
    qaul_rpc::{Modules, QaulRpc},
    qaul_rpc_chat as chat, qaul_rpc_subscribe as subscribe, qaul_rpc_user_accounts as accounts,
    qaul_rpc_users as users,
};
use qauld_rpc::{transport::ConnectInfo, RpcTransport, SocketTransport};
use tokio::sync::mpsc;
use uuid::Uuid;

pub use qaul_proto::{qaul_rpc_chat::ChatMessage, qaul_rpc_users::UserEntry};

const TIMEOUT: Duration = Duration::from_secs(10);
const PAGE_SIZE: u32 = 25;

/// The local user account the bot acts as
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: Vec<u8>,
    pub name: String,
}

pub struct Daemon {
    info: ConnectInfo,
    transport: Option<SocketTransport>,
}

impl Daemon {
    pub fn new(socket: &str) -> Self {
        Self {
            info: connect_info(socket),
            transport: None,
        }
    }

    /// Send a request. The connection is dropped on every error: qauld-rpc
    /// doesn't match responses to requests, so a late response would
    /// otherwise be taken for the answer to the next request.
    async fn request(
        &mut self,
        module: Modules,
        user_id: &[u8],
        data: Vec<u8>,
        expect_response: bool,
    ) -> Result<Vec<u8>> {
        let mut transport = match self.transport.take() {
            Some(transport) => transport,
            None => SocketTransport::connect(&self.info)
                .await
                .map_err(|e| anyhow!("can't connect to qauld: {e}"))?,
        };
        let request_id = Uuid::new_v4().to_string();
        let envelope = QaulRpc {
            module: module.into(),
            request_id: request_id.clone(),
            user_id: user_id.to_vec(),
            data,
        };
        let response = transport
            .request(envelope, TIMEOUT, expect_response)
            .await
            .map_err(|e| anyhow!("qauld request failed: {e}"))?;
        let data = match response {
            Some(response) if response.request_id != request_id => {
                bail!("qauld answered a different request")
            }
            Some(response) => response.data,
            None => Vec::new(),
        };
        self.transport = Some(transport);
        Ok(data)
    }

    /// The default user account of the daemon
    pub async fn account(&mut self) -> Result<Account> {
        use accounts::user_accounts::Message;
        let request = accounts::UserAccounts {
            message: Some(Message::GetDefaultUserAccount(true)),
        };
        let data = self
            .request(Modules::Useraccounts, &[], request.encode_to_vec(), true)
            .await?;
        match accounts::UserAccounts::decode(&data[..])?.message {
            Some(Message::DefaultUserAccount(account)) => {
                let account = account
                    .my_user_account
                    .context("qauld has no user account")?;
                Ok(Account {
                    id: account.id,
                    name: account.name,
                })
            }
            _ => bail!("unexpected response to the user account request"),
        }
    }

    async fn users_request(
        &mut self,
        account: &Account,
        message: users::users::Message,
    ) -> Result<users::users::Message> {
        let request = users::Users {
            message: Some(message),
        };
        let data = self
            .request(Modules::Users, &account.id, request.encode_to_vec(), true)
            .await?;
        users::Users::decode(&data[..])?
            .message
            .context("empty users response")
    }

    /// The user's current profile, including the avatar
    pub async fn user(&mut self, account: &Account, id: &[u8]) -> Result<UserEntry> {
        use users::users::Message;
        let request = Message::GetUserByIdRequest(users::GetUserByIdRequest {
            user_id: id.to_vec(),
        });
        match self.users_request(account, request).await? {
            Message::GetUserByIdResponse(response) => response.user.context("user not found"),
            _ => bail!("unexpected response to the user request"),
        }
    }

    async fn online_users_page(
        &mut self,
        account: &Account,
        offset: u32,
        limit: u32,
    ) -> Result<users::UserList> {
        use users::users::Message;
        let request = Message::UserOnlineRequest(users::UserOnlineRequest { offset, limit });
        match self.users_request(account, request).await? {
            Message::UserList(list) => Ok(list),
            _ => bail!("unexpected response to the online users request"),
        }
    }

    /// All users which are currently reachable.
    ///
    /// The list contains the avatars, and qauld closes the connection instead
    /// of sending a response above 64 KiB. Pages which fail are therefore
    /// split, until only the user which can't be transferred is skipped.
    pub async fn online_users(&mut self, account: &Account) -> Result<Vec<UserEntry>> {
        let mut found = Vec::new();
        let mut pages = vec![(0, PAGE_SIZE)];
        while let Some((offset, limit)) = pages.pop() {
            match self.online_users_page(account, offset, limit).await {
                Ok(list) => {
                    let is_last_page = offset % PAGE_SIZE + limit == PAGE_SIZE;
                    if is_last_page && list.user.len() as u32 == limit {
                        pages.push((offset + limit, PAGE_SIZE));
                    }
                    found.extend(list.user);
                }
                Err(e) => {
                    // the daemon itself is gone: no use in trying further
                    self.account().await?;
                    if limit > 1 {
                        let half = limit / 2;
                        pages.push((offset + half, limit - half));
                        pages.push((offset, half));
                    } else {
                        log::warn!("skipping user at position {offset}: {e}");
                        if (offset + 1) % PAGE_SIZE == 0 {
                            pages.push((offset + 1, PAGE_SIZE));
                        }
                    }
                }
            }
        }
        Ok(found)
    }

    /// Hand over a private chat message to the daemon.
    ///
    /// The daemon doesn't answer this request, the message shows up in the
    /// conversation when it was accepted.
    pub async fn send_message(
        &mut self,
        account: &Account,
        user_id: &[u8],
        text: &str,
    ) -> Result<()> {
        let request = chat::Chat {
            message: Some(chat::chat::Message::Send(chat::ChatMessageSend {
                group_id: direct_group_id(&account.id, user_id)?,
                content: text.to_string(),
            })),
        };
        self.request(Modules::Chat, &account.id, request.encode_to_vec(), false)
            .await?;
        Ok(())
    }

    /// All messages of the private chat with a user, oldest first
    pub async fn conversation(
        &mut self,
        account: &Account,
        user_id: &[u8],
    ) -> Result<Vec<ChatMessage>> {
        use chat::chat::Message;
        let request = chat::Chat {
            message: Some(Message::ConversationRequest(
                chat::ChatConversationRequest {
                    group_id: direct_group_id(&account.id, user_id)?,
                    last_index: 0,
                },
            )),
        };
        let data = self
            .request(Modules::Chat, &account.id, request.encode_to_vec(), true)
            .await?;
        match chat::Chat::decode(&data[..])?.message {
            Some(Message::ConversationList(list)) => Ok(list.message_list),
            _ => bail!("unexpected response to the conversation request"),
        }
    }
}

fn connect_info(socket: &str) -> ConnectInfo {
    ConnectInfo {
        socket: Some(socket.to_string()),
        dir: None,
    }
}

/// The id of the private chat between two users: both 8 byte short ids
/// (part of the user id) in ascending order. Mirrors libqaul's
/// `GroupId::from_peers`.
pub fn direct_group_id(user_1: &[u8], user_2: &[u8]) -> Result<Vec<u8>> {
    let short_id = |id: &[u8]| {
        id.get(6..14)
            .map(<[u8]>::to_vec)
            .context("invalid qaul user id")
    };
    let mut ids = [short_id(user_1)?, short_id(user_2)?];
    ids.sort();
    Ok(ids.concat())
}

/// The text of a chat message, `None` for files and group events
pub fn message_text(message: &ChatMessage) -> Option<String> {
    use chat::chat_content_message::Message;
    match chat::ChatContentMessage::decode(&message.content[..])
        .ok()?
        .message?
    {
        Message::ChatContent(content) => Some(content.text),
        _ => None,
    }
}

/// Whether the receiver of a private message confirmed its reception
pub fn is_confirmed(message: &ChatMessage) -> bool {
    !message.message_reception_confirmed.is_empty()
        || matches!(
            message.status(),
            chat::MessageStatus::Confirmed | chat::MessageStatus::ConfirmedByAll
        )
}

pub enum Incoming {
    /// The subscription was (re-)established. Messages may have been missed.
    Subscribed,
    Message(subscribe::ChatMessageEvent),
}

/// Subscribe to the daemon's events and forward incoming chat messages.
/// Reconnects forever, returns when the receiver is dropped.
pub async fn forward_messages(socket: String, tx: mpsc::Sender<Incoming>) {
    while !tx.is_closed() {
        if let Err(e) = subscription(&socket, &tx).await {
            log::warn!("message subscription: {e}");
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn subscription(socket: &str, tx: &mpsc::Sender<Incoming>) -> Result<()> {
    let transport = SocketTransport::connect(&connect_info(socket))
        .await
        .map_err(|e| anyhow!("can't connect to qauld: {e}"))?;
    let mut framed = transport.into_framed();

    let request = subscribe::Subscribe {
        message: Some(subscribe::subscribe::Message::Request(
            subscribe::SubscribeRequest {
                topics: vec!["chat.message".to_string()],
            },
        )),
    };
    let envelope = QaulRpc {
        module: Modules::Subscribe.into(),
        request_id: Uuid::new_v4().to_string(),
        user_id: Vec::new(),
        data: request.encode_to_vec(),
    };
    framed
        .send(prost::bytes::Bytes::from(envelope.encode_to_vec()))
        .await?;
    // The request isn't acknowledged. Give the daemon time to process it, so
    // that nothing falls between reading the conversations and the events.
    tokio::time::sleep(Duration::from_millis(500)).await;
    tx.send(Incoming::Subscribed).await?;

    while let Some(frame) = framed.next().await {
        let envelope = QaulRpc::decode(&frame?[..])?;
        let Some(subscribe::subscribe::Message::Event(event)) =
            subscribe::Subscribe::decode(&envelope.data[..])?.message
        else {
            continue;
        };
        if event.topic == "chat.message" {
            let message = subscribe::ChatMessageEvent::decode(&event.payload[..])?;
            tx.send(Incoming::Message(message)).await?;
        }
    }
    bail!("connection closed by qauld")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_group_id_is_symmetric() {
        let a: Vec<u8> = (100..138).collect();
        let b: Vec<u8> = (0..38).collect();
        let id = direct_group_id(&a, &b).unwrap();
        assert_eq!(
            id,
            [6, 7, 8, 9, 10, 11, 12, 13, 106, 107, 108, 109, 110, 111, 112, 113]
        );
        assert_eq!(id, direct_group_id(&b, &a).unwrap());
        assert!(direct_group_id(&a, &[1, 2]).is_err());
    }
}
