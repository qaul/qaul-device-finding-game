# qaul Device Finding Game

A communication game over the [qaul app](https://github.com/qaul/qaul.net).
People discover nearby qaul devices with their qaul app, and get points for interacting
with them. The points are reported and shown on a leaderboard.

| Folder          | Content                                                              |
| --------------- | -------------------------------------------------------------------- |
| `qauld-bot`     | The bot. Runs next to a `qauld` daemon, e.g. on a raspberry pi       |
| `leaderboard`   | Web server which receives the bots' reports and serves the web page  |
| `game-protocol` | The signed reports, shared by both                                   |
| `deploy`        | systemd units                                                        |

## How it works

1. The bot asks `qauld` every few seconds for the users which are online. A user
   on a neighbouring node (one hop, over LAN or BLE) who was never seen before gets
   the welcome message with the code word in a private chat.
2. When the user's app confirms the reception, the bot reports `welcome_delivered`.
3. When the user sends a message containing the code word, the bot answers with the
   success message and reports `code_word_received`. Any other message is answered
   with the wrong code word message. After the success the bot stays silent.

Each user can get each event once per bot. The bot stores reports until the
leaderboard has accepted them, and reads the messages it missed after a restart,
so neither has to be online all the time.

## Build

Needs Rust and `protoc` (for the protocol definitions of qaul).

    cargo build --release
    cargo test

The binaries are `target/release/qauld-bot` and `target/release/leaderboard`.

## Set up the Leaderboard

    cp leaderboard/config.example.toml leaderboard/config.toml
    target/release/leaderboard --config leaderboard/config.toml

It listens on `127.0.0.1:8080`. For the internet, put a reverse proxy with TLS in
front of it. `/api/v1/updates` is a stream of server-sent events, the proxy must
not buffer it (nginx: `proxy_buffering off;`).

## Set up a Bot

1. Start `qauld` in its data directory, the name is what the players see:
   `qauld --name "Entrance Bot"`. An avatar can be set with
   `qauld-ctl account update --avatar picture.jpg`.
2. `cp qauld-bot/config.example.toml qauld-bot/config.toml`, then set the code word,
   the texts, the path to `qauld.sock` and the URL of the leaderboard.
3. Start the bot as the same user as `qauld`:
   `qauld-bot --config config.toml`
4. Add the bot's qaul user ID to the leaderboard's configuration, and restart the
   leaderboard. The ID is shown in the qaul app, and in the first log line of the bot.

   ```toml
   [[bots]]
   user_id = "12D3KooW…"
   name = "Entrance"

   [[bots]]
   user_id = "12D3KooW…"
   # without a name, the bot's qaul user name is shown
   ```

Good to know:

- The reports are signed with the key of the bot's qaul account, which the bot reads
  from the `config.yaml` next to `qauld.sock`. Keep this file private, and make a
  backup: without it, the bot gets a new user ID.
- **Every bot needs its own** `qauld` data directory and `state_dir`: don't copy them
  when cloning an SD card. `state_dir` holds the list of welcomed users, without it
  the bot welcomes everybody again.
- Bots which can connect directly to each other should be listed in each other's
  `ignore_users`. Otherwise they welcome each other and exchange up to
  `max_wrong_replies` messages. They never show up as players.
- Set `RUST_LOG=debug` for more output.

## Reports

`POST /api/v1/reports` with a JSON body:

```json
{
  "event": "welcome_delivered",
  "occurred_at": 1798403182364,
  "user": { "id": "12D3KooW…", "name": "Ada", "avatar": "base64, optional" },
  "bot": { "id": "12D3KooW…", "name": "Entrance Bot" }
}
```

The header `x-bot-signature` is the hex encoded ed25519 signature of
`"qaul-bot-report-v1\0"` followed by the body bytes, made with the key of the bot's
qaul account. The public key is part of the bot's user ID.
