# Deploy a qauld-bot on a Raspberry Pi

This example sets up one bot, called "Entrance Bot", on a Raspberry Pi with the
64-bit Raspberry Pi OS (Debian 12 or newer). Run all commands on the Raspberry Pi,
unless noted otherwise.

At the end, two services run as the user `qaul`:

| Service     | Program                    | Data                                 |
| ----------- | -------------------------- | ------------------------------------ |
| `qauld`     | `/usr/bin/qauld`           | `/var/lib/qauld` (qaul account)      |
| `qauld-bot` | `/usr/local/bin/qauld-bot` | `/var/lib/qauld-bot` (configuration) |

The leaderboard has to run already, see the [main README](../README.md).

## 1. Install qauld

`uname -m` must print `aarch64`, and `dpkg --print-architecture` must print `arm64`.

```sh
sudo apt update
sudo apt install -y curl git bluez

cd /tmp
VERSION=v2.0.0-rc.10
curl -fLO https://github.com/qaul/qaul.net/releases/download/$VERSION/qauld_arm64.deb
curl -fLO https://github.com/qaul/qaul.net/releases/download/$VERSION/qauld-ctl_arm64.deb
sudo apt install -y ./qauld_arm64.deb ./qauld-ctl_arm64.deb
```

## 2. Build the bot

This is needed only once: copy the program to the other Raspberry Pis, see
[More bots](#more-bots). Rust comes from [rustup](https://rustup.rs), because the
version in Debian can be too old.

```sh
sudo apt install -y build-essential protobuf-compiler
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. "$HOME/.cargo/env"

git clone https://github.com/qaul/qaul-device-finding-game.git ~/qaul-device-finding-game
cd ~/qaul-device-finding-game
cargo build --release -p qauld-bot
sudo install -m 755 target/release/qauld-bot /usr/local/bin/
```

If the Raspberry Pi runs out of memory, build with `cargo build --release -p qauld-bot -j 1`.

## 3. Start qauld

```sh
sudo useradd --system --home-dir /var/lib/qauld --shell /usr/sbin/nologin qauld
sudo usermod -aG bluetooth qauld

cd ~/qaul-device-finding-game
sudo cp deploy/qauld.service deploy/qauld-bot.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo rfkill unblock bluetooth
sudo systemctl enable --now qauld
```

The first start creates the qaul account. Give it the name and the picture which the
players see. Use a small picture, e.g. 256x256 pixels and less than 20 KB:

```sh
sudo qauld-ctl -s /var/lib/qauld/qauld.sock account update --name "Entrance Bot" --avatar ~/avatar.jpg
```

Check the connections, LAN and BLE should be running:

```sh
sudo qauld-ctl -s /var/lib/qauld/qauld.sock transports list
```

## 4. Configure the bot

```sh
cd ~/qaul-device-finding-game
sudo install -d -o qauld -g qauld -m 700 /var/lib/qauld-bot
sudo install -o qauld -g qauld -m 600 qauld-bot/config.example.toml /var/lib/qauld-bot/config.toml
sudo nano /var/lib/qauld-bot/config.toml
```

Set at least these two values, and adapt the messages:

```toml
[messages]
code_word = "mesh potato"                  # a different one for every bot

[leaderboard]
url = "https://leaderboard.example.org"
```

`socket` and `state_dir` already fit to this setup.

## 5. Allow the bot on the leaderboard

Print the qaul user ID of the bot:

```sh
sudo qauld-ctl -s /var/lib/qauld/qauld.sock account default
```

**On the server**, add it to the end of the leaderboard's `config.toml`:

```toml
[[bots]]
user_id = "12D3KooW..."
name = "Entrance"
```

and restart the leaderboard:

```sh
sudo systemctl restart leaderboard
```

## 6. Start the bot

```sh
sudo systemctl enable --now qauld-bot
sudo journalctl -u qauld-bot -f
```

The log shows `connected as Entrance Bot`, and then `listening for messages`. To test
it, open the qaul app on a phone near the bot or in the same LAN. The welcome message
arrives, and the phone's user shows up on the leaderboard.

## More bots

Install the next Raspberry Pi with the same steps, but copy the program instead of
building it (step 2). On the Raspberry Pi which built it:

```sh
scp /usr/local/bin/qauld-bot pi@bot2.local:
scp -r ~/qaul-device-finding-game/deploy pi@bot2.local:
scp ~/qaul-device-finding-game/qauld-bot/config.example.toml pi@bot2.local:
```

On the new one, install the files in place of the `cp` and `install` commands above
which use `~/qaul-device-finding-game`:

```sh
sudo install -m 755 ~/qauld-bot /usr/local/bin/
sudo cp ~/deploy/qauld.service ~/deploy/qauld-bot.service /etc/systemd/system/
sudo install -d -o qauld -g qauld -m 700 /var/lib/qauld-bot
sudo install -o qauld -g qauld -m 600 ~/config.example.toml /var/lib/qauld-bot/config.toml
```

If you clone the SD card instead, do it **before step 3**. Otherwise all bots have the
same qaul account.

Bots which are close to each other should not play with each other. Add the user IDs of
the other bots to `ignore_users` in `/var/lib/qauld-bot/config.toml`, and restart the bot.

## Maintenance

```sh
# status and logs
systemctl status qauld qauld-bot
sudo journalctl -u qauld -u qauld-bot --since today

# apply a changed configuration
sudo systemctl restart qauld-bot

# who is around?
sudo qauld-ctl -s /var/lib/qauld/qauld.sock users online

# back up the account and the bot's memory. The archive contains the private key!
sudo systemctl stop qauld-bot qauld
sudo sh -c 'umask 077; tar czf /root/qaul-bot-backup.tar.gz -C /var/lib qauld qauld-bot'
sudo systemctl start qauld qauld-bot

# update the bot
cd ~/qaul-device-finding-game
git pull
cargo build --release -p qauld-bot
sudo install -m 755 target/release/qauld-bot /usr/local/bin/
sudo systemctl restart qauld-bot
```

## Problems

- `waiting for qauld at /var/lib/qauld/qauld.sock`: qauld isn't running, see
  `sudo journalctl -u qauld`.
- `bot is not on the allow list`: do step 5. The bot keeps the reports and sends them
  again, at most 5 minutes later.
- Nobody gets a welcome message: check `transports list` and `users online`. Many
  public Wi-Fi networks isolate their clients from each other, then only BLE works.
