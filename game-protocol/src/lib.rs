//! Reports sent from a qaul bot to the leaderboard.
//!
//! A report is a JSON document sent as HTTP POST body to [`REPORT_PATH`].
//! The bot signs the exact body bytes with the ed25519 key of its qaul account
//! and sends the hex encoded signature as HTTP header. A qaul user id contains
//! the public key, so the id of the bot is all that's needed to verify it.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

pub const REPORT_PATH: &str = "/api/v1/reports";
pub const SIGNATURE_HEADER: &str = "x-bot-signature";

/// Upper bound of a report body: two avatars of at most 64 KiB (the frame
/// limit of the qauld socket), base64 encoded, plus names and ids.
pub const MAX_REPORT_BYTES: usize = 256 * 1024;

/// A qaul user id is a libp2p peer id: these bytes, then the ed25519 public key.
const USER_ID_PREFIX: [u8; 6] = [0x00, 0x24, 0x08, 0x01, 0x12, 0x20];

/// Prepended to the signed bytes, so a signature can't be reused elsewhere.
const SIGNATURE_CONTEXT: &[u8] = b"qaul-bot-report-v1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// The user's qaul app confirmed the reception of the welcome message.
    WelcomeDelivered,
    /// The user sent the correct code word back.
    CodeWordReceived,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WelcomeDelivered => "welcome_delivered",
            Self::CodeWordReceived => "code_word_received",
        }
    }
}

/// The public qaul profile of a user or a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// base58 encoded qaul user id
    pub id: String,
    pub name: String,
    /// avatar image bytes, if the profile has one
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "base64_bytes"
    )]
    pub avatar: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub event: EventKind,
    /// bot-side time of the event in milliseconds since the Unix epoch
    pub occurred_at: u64,
    pub user: Profile,
    pub bot: Profile,
}

fn signed_bytes(body: &[u8]) -> Vec<u8> {
    [SIGNATURE_CONTEXT, body].concat()
}

/// Sign a report body, returns the hex encoded signature.
pub fn sign(key: &SigningKey, body: &[u8]) -> String {
    hex::encode(key.sign(&signed_bytes(body)).to_bytes())
}

/// The base58 encoded qaul user id of the account with this key.
pub fn user_id(key: &SigningKey) -> String {
    let public_key = key.verifying_key().to_bytes();
    bs58::encode([&USER_ID_PREFIX[..], &public_key].concat()).into_string()
}

/// The public key contained in a base58 encoded qaul user id.
pub fn parse_user_id(id: &str) -> Option<VerifyingKey> {
    let bytes = bs58::decode(id).into_vec().ok()?;
    let public_key = bytes.strip_prefix(&USER_ID_PREFIX)?;
    VerifyingKey::from_bytes(public_key.try_into().ok()?).ok()
}

pub fn verify(key: &VerifyingKey, body: &[u8], hex_signature: &str) -> bool {
    let mut bytes = [0u8; 64];
    if hex::decode_to_slice(hex_signature, &mut bytes).is_err() {
        return false;
    }
    key.verify_strict(&signed_bytes(body), &Signature::from_bytes(&bytes))
        .is_ok()
}

mod base64_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => s.serialize_some(&STANDARD.encode(bytes)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|text| STANDARD.decode(text).map_err(serde::de::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_covers_the_body() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = parse_user_id(&user_id(&key)).unwrap();
        let signature = sign(&key, b"hello");
        assert!(verify(&public, b"hello", &signature));
        assert!(!verify(&public, b"hell0", &signature));
        assert!(!verify(&public, b"hello", "nonsense"));

        let other = SigningKey::from_bytes(&[8; 32]).verifying_key();
        assert!(!verify(&other, b"hello", &signature));
    }

    #[test]
    fn user_id_contains_the_public_key() {
        // created by qauld
        let id = "12D3KooWPDqkK5RWtYzitR9JpA4eVVcrN5uWK9iG43X1sAWNxeHS";
        assert!(parse_user_id(id).is_some());
        assert!(parse_user_id(&id[1..]).is_none());
        assert!(parse_user_id(&id.to_lowercase()).is_none());

        let key = SigningKey::from_bytes(&[7; 32]);
        assert!(user_id(&key).starts_with("12D3KooW"));
        assert_eq!(parse_user_id(&user_id(&key)), Some(key.verifying_key()));
    }

    #[test]
    fn report_json_round_trip() {
        let mut report = Report {
            event: EventKind::CodeWordReceived,
            occurred_at: 42,
            user: Profile {
                id: "u".into(),
                name: "User".into(),
                avatar: Some(vec![0, 255]),
            },
            bot: Profile {
                id: "b".into(),
                name: "Bot".into(),
                avatar: None,
            },
        };
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains(r#""event":"code_word_received""#));
        assert_eq!(serde_json::from_str::<Report>(&json).unwrap(), report);

        report.user.avatar = None;
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("avatar"));
        assert_eq!(serde_json::from_str::<Report>(&json).unwrap(), report);
    }
}
