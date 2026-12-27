//! Web server: receives the reports of the bots and serves the web page

use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Router,
};
use futures::{Stream, StreamExt};
use game_protocol::{Report, MAX_REPORT_BYTES, REPORT_PATH, SIGNATURE_HEADER};
use tokio::sync::watch;
use tokio_stream::wrappers::WatchStream;
use tower_http::{compression::CompressionLayer, set_header::SetResponseHeaderLayer};

use crate::{avatar, config::Config, store::Store};

const SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'";

pub struct App {
    config: Config,
    store: Mutex<Store>,
    /// The current leaderboard as JSON document
    board: watch::Sender<Bytes>,
}

impl App {
    pub fn new(config: Config, store: Store) -> Result<Arc<Self>> {
        let board = watch::Sender::new(render(&config, &store)?);
        Ok(Arc::new(Self {
            config,
            store: Mutex::new(store),
            board,
        }))
    }

    fn record(&self, report: &Report) -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let mut store = self.store.lock().expect("store lock");
        store.record(report, now)?;
        let board = render(&self.config, &store)?;
        // still holding the lock, so that an older board can't replace a newer one
        self.board.send_if_modified(|current| {
            let changed = *current != board;
            *current = board;
            changed
        });
        Ok(())
    }
}

fn render(config: &Config, store: &Store) -> Result<Bytes> {
    let board = serde_json::json!({
        "title": config.title,
        "points": config.points,
        "bot_count": config.bots.len(),
        "users": store.leaderboard(config)?,
    });
    Ok(serde_json::to_vec(&board)?.into())
}

pub fn router(app: Arc<App>) -> Router {
    let set_header =
        |name, value| SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value));
    Router::new()
        .route(
            "/",
            get(|| {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../static/index.html"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| asset("text/css", include_str!("../static/style.css"))),
        )
        .route(
            "/app.js",
            get(|| asset("text/javascript", include_str!("../static/app.js"))),
        )
        .route(
            "/logo.svg",
            get(|| asset("image/svg+xml", include_str!("../static/logo.svg"))),
        )
        .route("/api/v1/leaderboard", get(leaderboard))
        .route("/avatars/users/{id}", get(user_avatar))
        .route("/avatars/bots/{id}", get(bot_avatar))
        .route(
            REPORT_PATH,
            post(report).layer(DefaultBodyLimit::max(MAX_REPORT_BYTES)),
        )
        .layer(CompressionLayer::new())
        // not compressed, events have to be sent immediately
        .route("/api/v1/updates", get(updates))
        .layer(set_header(header::CONTENT_SECURITY_POLICY, SECURITY_POLICY))
        .layer(set_header(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .with_state(app)
}

async fn asset(media_type: &'static str, content: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, media_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        content,
    )
}

async fn leaderboard(State(app): State<Arc<App>>) -> impl IntoResponse {
    let board = app.board.borrow().clone();
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        board,
    )
}

/// Tells the web pages when to fetch the leaderboard: immediately, and after
/// every change, but at most once per second.
async fn updates(
    State(app): State<Arc<App>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let changes = WatchStream::new(app.board.subscribe());
    let events = changes.enumerate().then(|(index, _)| async move {
        if index > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(Event::default().data("changed"))
    });
    Sse::new(events).keep_alive(KeepAlive::default())
}

async fn user_avatar(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let avatar = app.store.lock().expect("store lock").user_avatar(&id);
    avatar_response(avatar)
}

async fn bot_avatar(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let avatar = app.store.lock().expect("store lock").bot_avatar(&id);
    avatar_response(avatar)
}

fn avatar_response(avatar: Result<Option<Vec<u8>>>) -> Response {
    let bytes = match avatar {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return internal_error(e),
    };
    let Some(media_type) = avatar::media_type(&bytes) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let headers = [
        (header::CONTENT_TYPE, media_type),
        (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
    ];
    (headers, bytes).into_response()
}

fn internal_error(e: anyhow::Error) -> Response {
    log::error!("{e:#}");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

/// Receive a signed report from a bot
async fn report(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    let report: Report = match serde_json::from_slice(&body) {
        Ok(report) => report,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("invalid report: {e}")).into_response(),
    };
    let bot_id = &report.bot.id;
    let key = match game_protocol::parse_user_id(bot_id) {
        Some(key) if app.config.bots.contains_key(bot_id) => key,
        _ => {
            log::warn!("rejected a report from a bot which is not on the allow list");
            return (StatusCode::FORBIDDEN, "bot is not on the allow list").into_response();
        }
    };
    let signature = headers
        .get(SIGNATURE_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !game_protocol::verify(&key, &body, signature) {
        log::warn!("rejected a report with an invalid signature for bot {bot_id}");
        return (StatusCode::UNAUTHORIZED, "invalid signature").into_response();
    }
    if !is_qaul_id(&report.user.id) {
        return (StatusCode::BAD_REQUEST, "invalid qaul user id").into_response();
    }

    let result = tokio::task::spawn_blocking(move || {
        app.record(&report)?;
        log::info!(
            "{}: {} from {}",
            report.bot.name,
            report.event.as_str(),
            report.user.name
        );
        Ok(())
    });
    match result
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal_error(e),
    }
}

/// qaul user ids are the base58 encoded 38 bytes of an ed25519 peer id
fn is_qaul_id(id: &str) -> bool {
    id.len() < 60
        && bs58::decode(id)
            .into_vec()
            .is_ok_and(|bytes| bytes.len() == 38)
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use ed25519_dalek::SigningKey;
    use game_protocol::{EventKind, Profile};
    use tower::ServiceExt;

    use super::*;

    fn app(key: &SigningKey) -> Arc<App> {
        let config = format!(
            "{}\n[[bots]]\nuser_id = \"{}\"\nname = \"Entrance\"",
            include_str!("../config.example.toml"),
            game_protocol::user_id(key)
        );
        App::new(Config::parse(&config).unwrap(), Store::in_memory()).unwrap()
    }

    fn report_body(bot: &SigningKey, user_avatar: &[u8]) -> Vec<u8> {
        serde_json::to_vec(&Report {
            event: EventKind::WelcomeDelivered,
            occurred_at: 1,
            user: Profile {
                id: bs58::encode([1; 38]).into_string(),
                name: "Ada Lovelace".into(),
                avatar: Some(user_avatar.to_vec()),
            },
            bot: Profile {
                id: game_protocol::user_id(bot),
                name: "Bot".into(),
                avatar: None,
            },
        })
        .unwrap()
    }

    async fn post(app: &Arc<App>, signature: String, body: Vec<u8>) -> StatusCode {
        let request = Request::post(REPORT_PATH)
            .header(SIGNATURE_HEADER, signature)
            .body(Body::from(body))
            .unwrap();
        router(app.clone()).oneshot(request).await.unwrap().status()
    }

    async fn get(app: &Arc<App>, path: &str) -> (StatusCode, HeaderMap, Bytes) {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let (parts, body) = router(app.clone())
            .oneshot(request)
            .await
            .unwrap()
            .into_parts();
        (
            parts.status,
            parts.headers,
            axum::body::to_bytes(body, usize::MAX).await.unwrap(),
        )
    }

    #[tokio::test]
    async fn accepts_only_signed_reports_of_allowed_bots() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let stranger = SigningKey::from_bytes(&[2; 32]);
        let app = app(&key);
        let body = report_body(&key, b"GIF89a");
        let sign = |key, body: &[u8]| game_protocol::sign(key, body);

        let foreign = report_body(&stranger, b"GIF89a");
        let status = post(&app, sign(&stranger, &foreign), foreign).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let status = post(&app, sign(&stranger, &body), body.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let status = post(&app, sign(&key, b"{}"), b"{}".to_vec()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(app
            .board
            .borrow()
            .windows(11)
            .any(|w| w == br#""users":[]}"#));

        let mut updates = app.board.subscribe();
        let status = post(&app, sign(&key, &body), body.clone()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(updates.has_changed().unwrap());
        updates.mark_unchanged();
        // a repeated report is fine, but changes nothing
        let status = post(&app, sign(&key, &body), body).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!updates.has_changed().unwrap());

        let (_, _, json) = get(&app, "/api/v1/leaderboard").await;
        let board: serde_json::Value = serde_json::from_slice(&json).unwrap();
        let user = &board["users"][0];
        assert_eq!(user["name"], "Ada Lovelace");
        assert_eq!(user["points"], 1);
        assert_eq!(user["avatar"]["initials"], "AL");
        assert_eq!(user["bots"][0]["name"], "Entrance");
        let (status, headers, bytes) = get(&app, user["avatar"]["image"].as_str().unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/gif");
        assert_eq!(&bytes[..], b"GIF89a");
    }

    #[tokio::test]
    async fn active_content_is_not_served_as_avatar() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let app = app(&key);
        let body = report_body(&key, b"<svg/>");
        post(&app, game_protocol::sign(&key, &body), body).await;
        let id = bs58::encode([1; 38]).into_string();
        let (status, headers, _) = get(&app, &format!("/avatars/users/{id}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
    }

    #[tokio::test]
    async fn serves_the_web_page() {
        let app = app(&SigningKey::from_bytes(&[1; 32]));
        for path in ["/", "/style.css", "/app.js", "/logo.svg"] {
            assert_eq!(get(&app, path).await.0, StatusCode::OK, "{path}");
        }
    }
}
