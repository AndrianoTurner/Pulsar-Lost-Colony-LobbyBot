# PULSAR: Lost Colony Lobby Bot

[English](#english) · [Русский](#русский)

![Three regional Discord lobby embeds](docs/embed-example.png)

## English

The bot lists open and private PULSAR: Lost Colony games in Discord. It updates one pinned message per channel, even across multiple servers. Its Discord status shows the number of games and human players, for example `Watching 3 games · 8 players`.

### Set up Discord

1. Create a bot in the [Discord Developer Portal](https://discord.com/developers/applications) and invite it to each server.
2. In each text channel, grant **View Channel**, **Send Messages**, **Read Message History**, **Embed Links** and **Manage Messages** so the bot can post and pin the list.
3. Copy each channel’s numeric ID. Save just the bot token in a file only the bot’s account can read (`chmod 600`). One token works for all channels.

### Build and run

From the repository root, run the command below with your token file and channel IDs. You need Rust and Cargo. With Nix, run `nix develop` first to get both.

```sh
cargo run --release --locked -- \
  --token-file /run/secrets/pulsar-discord-token \
  --channel-id 123456789012345678 \
  --channel-id 234567890123456789
```

To build without running, use `cargo build --release --locked` or `nix build`. With Nix, run `./result/bin/pulsar-lobby-bot` with the same flags. On `x86_64-linux`, `nix build .#static` produces a standalone binary that needs neither Nix nor shared libraries.

### Configuration

| Flag | Environment variable | Value |
| --- | --- | --- |
| `--token-file` | `TOKEN_FILE` | Token file. Defaults to `$CREDENTIALS_DIRECTORY/token` under systemd. |
| `--channel-id` | `CHANNEL_IDS` | At least one channel ID. Repeat the flag or separate IDs with commas in `CHANNEL_IDS`. |
| `--game-version` | `GAME_VERSION` | Photon version, default `v1.2.10_1.104`. |
| `--proxy` | `PHOTON_PROXY` | HTTP CONNECT proxy: `http://[user:pass@]host[:port]`. Default port: 80. |
| `--listen-address` | `LISTEN_ADDRESS` | HTTP API address, e.g. `127.0.0.1:3000`. Off by default. |

`--proxy` overrides `PHOTON_PROXY`. If neither is set, the bot connects directly and ignores other proxy variables.

After a restart, the bot looks for its message in pinned messages first, then in recent history. If one channel fails, the others still update. The status flags unavailable regions and shows `? players` when the human count is uncertain.

Logs go to stderr at `info` level. Set `RUST_LOG=debug` for more detail. Logs exclude the token, proxy credentials and Steam IDs.

### Rooms API

Start the bot with `--listen-address 127.0.0.1:3000`, then run `curl http://127.0.0.1:3000/rooms`. The [JSON response](#get-rooms) lists `au`, `eu` and `us` in that order. `rooms` is `[]` for an empty region and `null` for an unavailable one. Unknown values are `null`. Credentials and Steam IDs are omitted.

**The API has no authentication.** Keep it on `127.0.0.1` for local use. If you bind to `0.0.0.0` or publish it through a proxy, restrict access with a firewall or reverse proxy.

### NixOS module

Add the repository as a flake input and import its module as in the [NixOS example](#nixos). Set `channelIds` to at least one ID and `tokenFile` to an absolute path outside the Nix store. The module passes the token to systemd as a credential.

The service environment is world-readable. The `proxy` option rejects URLs containing `@`. Never put credentials in it.

## Русский

Бот показывает в Discord список открытых и закрытых игр PULSAR: Lost Colony. В каждом канале он закрепляет одно сообщение и обновляет его. В статусе бот показывает число игр и игроков без учёта ботов: `Watching 3 games · 8 players`.

### Настройка Discord

1. Создайте бота в [Discord Developer Portal](https://discord.com/developers/applications) и пригласите его на нужные серверы.
2. В каждом текстовом канале дайте боту права **View Channel**, **Send Messages**, **Read Message History**, **Embed Links** и **Manage Messages**. Последнее нужно, чтобы закрепить список игр.
3. Скопируйте числовые ID каналов. Сохраните токен в отдельном файле и оставьте доступ только пользователю, от имени которого запускаете бота (`chmod 600`). Для всех серверов хватит одного токена.

### Сборка и запуск

Вам понадобятся Rust и Cargo. Если вы используете Nix, сначала выполните `nix develop`. Затем из корня репозитория запустите бота, указав свой путь к файлу с токеном и ID каналов:

```sh
cargo run --release --locked -- \
  --token-file /run/secrets/pulsar-discord-token \
  --channel-id 123456789012345678 \
  --channel-id 234567890123456789
```

Для сборки без запуска выполните `cargo build --release --locked` или `nix build`. После сборки через Nix запустите `./result/bin/pulsar-lobby-bot` с теми же параметрами. На `x86_64-linux` команда `nix build .#static` собирает исполняемый файл, которому не нужны ни Nix, ни динамические библиотеки.

### Параметры

| Флаг | Переменная окружения | Значение |
| --- | --- | --- |
| `--token-file` | `TOKEN_FILE` | Путь к файлу с токеном. В systemd по умолчанию `$CREDENTIALS_DIRECTORY/token`. |
| `--channel-id` | `CHANNEL_IDS` | Хотя бы один ID канала. Повторите флаг для каждого канала или перечислите ID через запятую в `CHANNEL_IDS`. |
| `--game-version` | `GAME_VERSION` | Версия Photon, по умолчанию `v1.2.10_1.104`. |
| `--proxy` | `PHOTON_PROXY` | HTTP CONNECT-прокси: `http://[user:pass@]host[:port]`. Порт по умолчанию: 80. |
| `--listen-address` | `LISTEN_ADDRESS` | Адрес HTTP API, например `127.0.0.1:3000`. По умолчанию API выключен. |

Флаг `--proxy` имеет приоритет над `PHOTON_PROXY`. Если оба параметра не заданы, бот подключается напрямую и игнорирует другие переменные прокси.

После перезапуска бот ищет свой список сначала в закреплённых сообщениях, затем среди последних сообщений канала. Сбой в одном канале не мешает обновлять остальные. В статусе бот отмечает недоступные регионы и показывает `? players`, если точное число игроков неизвестно.

Бот пишет логи в stderr. Уровень по умолчанию — `info`. Для подробных логов задайте `RUST_LOG=debug`. Токен, логин и пароль прокси, а также Steam ID в логи не попадают.

### API лобби

Запустите бота с `--listen-address 127.0.0.1:3000` и выполните `curl http://127.0.0.1:3000/rooms`. В [ответе](#get-rooms) регионы всегда идут в порядке `au`, `eu`, `us`. Если игр нет, в `rooms` будет `[]`, а если регион недоступен — `null`. Неизвестные значения бот заменяет на `null`. В ответе нет учётных данных и Steam ID.

**API доступен без пароля.** Для локального доступа оставьте `127.0.0.1`. Если укажете `0.0.0.0` или откроете порт через прокси, ограничьте доступ с помощью межсетевого экрана или обратного прокси.

### Модуль NixOS

Добавьте репозиторий во входы flake и подключите модуль, как в [примере](#nixos). В `channelIds` укажите хотя бы один ID канала, а в `tokenFile` — абсолютный путь к файлу вне Nix store. Модуль передаёт токен через механизм учётных данных systemd.

Переменные окружения службы видны всем пользователям. Не указывайте логин и пароль в `proxy`: модуль отклоняет адреса с символом `@`.

## GET /rooms

```json
{
  "version": "v1.2.10_1.104",
  "regions": [
    {
      "region": "au",
      "available": true,
      "rooms": [
        {
          "name": "Fresh Start",
          "occupancy": 2,
          "max_players": 5,
          "humans": 1,
          "bots": 1,
          "ship": "E_INTREPID",
          "private": false,
          "steam": true
        }
      ]
    },
    {"region": "eu", "available": true, "rooms": []},
    {"region": "us", "available": false, "rooms": null}
  ]
}
```

## NixOS

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    pulsar-lobby-bot.url = "path:/path/to/Pulsar-LC-Lobby-Bot";
  };

  outputs = { nixpkgs, pulsar-lobby-bot, ... }: {
    nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        pulsar-lobby-bot.nixosModules.default
        {
          services.pulsar-lobby-bot = {
            enable = true;
            tokenFile = "/run/secrets/pulsar-discord-token";
            channelIds = [ "123456789012345678" "234567890123456789" ];
            gameVersion = "v1.2.10_1.104";
            # proxy = "http://proxy.example:3128";
            # listenAddress = "127.0.0.1:3000";
          };
        }
      ];
    };
  };
}
```
