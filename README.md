# PULSAR: Lost Colony Lobby Bot

![Three regional Discord lobby embeds](docs/embed-example.png)

## English

The service monitors PULSAR: Lost Colony lobbies and publishes them to one or more Discord text channels as a status message in each channel that it edits in place. The bot can be invited to multiple Discord servers and channels; all configured channels share one bot token.

### Build and run

With Nix, enter the development shell or build the package directly:

```sh
nix develop
cargo run --release --locked -- \
  --token-file /run/secrets/pulsar-discord-token \
  --channel-id 123456789012345678 \
  --channel-id 234567890123456789 \
```

```sh
nix build
./result/bin/pulsar-lobby-bot \
  --token-file /run/secrets/pulsar-discord-token \
  --channel-id 123456789012345678 \
  --channel-id 234567890123456789 \
```

On x86_64-linux, `nix build .#static` produces a fully static binary (`./result/bin/pulsar-lobby-bot`) that does not require a Nix environment or dynamic libraries at runtime.

Without Nix, install Rust and Cargo, then build from the checkout (`cargo build --release --locked`).

Create a Discord application and bot in the Discord Developer Portal, then invite the bot to every server that contains your channels. In each configured channel it needs the permissions View Channel, Send Messages, Read Message History, Embed Links, and Manage Messages. Manage Messages lets the bot pin its status message so it can find it after restarts. Note the bot token and the numeric IDs of all channels where the status message should appear.

Create a token file containing only the bot token, readable by the bot but not world-readable:

```sh
printf '%s\n' 'YOUR_BOT_TOKEN' > /run/secrets/pulsar-discord-token
chmod 600 /run/secrets/pulsar-discord-token
```

Inside systemd, the credential name is `token`, read from `CREDENTIALS_DIRECTORY/token`. CLI flags correspond to environment variables:

- `--token-file` / `TOKEN_FILE` (overrides the systemd credential path)
- `--channel-id` / `CHANNEL_IDS` (repeat `--channel-id` or set `CHANNEL_IDS` to a comma-separated list of numeric Discord channel IDs; at least one is required)
- `--game-version` / `GAME_VERSION` (default `v1.2.10_1.104`)
- `--proxy` / `PHOTON_PROXY` (optional HTTP CONNECT proxy)
- `--listen-address` / `LISTEN_ADDRESS` (optional; the HTTP server is disabled unless set)

The proxy URL has the form `http://[user:pass@]host[:port]`, with port 80 by default. URL userinfo supplies optional HTTP Basic proxy authentication; credentials are redacted from logs, errors, and diagnostics. When neither `--proxy` nor `PHOTON_PROXY` is set, the bot connects directly and ignores ambient proxy environment variables. `--proxy` takes precedence over `PHOTON_PROXY`.

The bot keeps one status message per configured channel and edits it in place in that channel. After a restart it finds each channel's existing message among that channel's pinned messages (falling back to recent channel messages) and keeps it pinned; it creates a new message only after the old one is confirmed deleted. It does not use a state directory. A failure in one channel does not stop the bot from updating the other configured channels.

The bot also sets its Discord status through the Gateway from the latest published counts, shown for example as `Watching 3 games · 8 players`. `games` counts all listed games across regions with available data; `players` counts human players only, excluding bots. If a human count is unknown or inconsistent, it shows `? players`. Presence updates only after a successful status-message publish. When only some regions have data, it appends `· 1 region unavailable` or `· 2 regions unavailable`; when all three regions are unavailable, it shows `Watching PULSAR: Lost Colony · lobby data unavailable`. Presence reconnects automatically, and Gateway problems do not stop channel updates.

Logs go to stderr at `info` level by default; set `RUST_LOG` to adjust filtering (for example, `RUST_LOG=debug`). The bot token, proxy credentials, and Steam IDs are never logged.

### Public rooms API

The bot can also serve an unauthenticated JSON snapshot at `GET /rooms` when an address is configured with `--listen-address` or `LISTEN_ADDRESS`. The HTTP server is disabled by default and does not bind any port unless an address is set. It reads the same latest lobby data as the Discord message without exposing credentials or Steam IDs:

```sh
curl http://127.0.0.1:3000/rooms
```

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

All three regions are always listed in `au`, `eu`, `us` order. `rooms` is `[]` when the region has no games and `null` when its data is unavailable; unknown or inconsistent fields are `null`. Methods other than `GET` and `HEAD` return `405` with `Allow: GET,HEAD`; `HEAD /rooms` returns the same headers as `GET` without a response body, and other paths return `404`. Deliberately setting `0.0.0.0:<port>` (or exposing the port through a proxy) publishes this unauthenticated endpoint beyond loopback; restrict it with a firewall or reverse proxy if needed.

### NixOS module

Add the repository as a local flake input and enable the module. `tokenFile` must be an absolute path outside the Nix store; the module loads it as a systemd credential and runs the bot with a dynamic user and no state directory. `channelIds` is the required non-empty list of numeric Discord channel IDs; each configured channel gets its own pinned status message. `services.pulsar-lobby-bot.proxy` must be credential-free and cannot contain `@` because the unit environment is world-readable; supply authenticated proxy URLs only through `--proxy` or `PHOTON_PROXY`:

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
            # proxy = "http://proxy.example:3128"; # optional; null connects directly
            # listenAddress = "127.0.0.1:3000"; # null (default) disables the unauthenticated API; 0.0.0.0:<port> exposes it
          };
        }
      ];
    };
  };
}
```

## Русский

Сервис отслеживает игры PULSAR: Lost Colony и публикует их список в один или несколько текстовых каналов Discord — по сообщению-статусу в каждом канале, которое обновляется на месте. Бота можно пригласить на несколько серверов и каналов Discord; все настроенные каналы используют один токен бота.

### Сборка и запуск

С Nix можно войти в оболочку разработки или сразу собрать пакет:

```sh
nix develop
cargo run --release --locked -- \
  --token-file /run/secrets/pulsar-discord-token \
  --channel-id 123456789012345678 \
  --channel-id 234567890123456789 \
```

```sh
nix build
./result/bin/pulsar-lobby-bot \
  --token-file /run/secrets/pulsar-discord-token \
  --channel-id 123456789012345678 \
  --channel-id 234567890123456789 \
```

На x86_64-linux команда `nix build .#static` собирает полностью статический бинарный файл (`./result/bin/pulsar-lobby-bot`), которому во время работы не нужны окружение Nix или динамические библиотеки.

Без Nix установите Rust и Cargo и соберите проект из checkout (`cargo build --release --locked`).

Создайте приложение с ботом в Discord Developer Portal, затем пригласите бота на каждый сервер, где находятся нужные каналы. В каждом настроенном канале ему нужны права View Channel, Send Messages, Read Message History, Embed Links и Manage Messages. Право Manage Messages позволяет боту закрепить сообщение-статус, чтобы находить его после перезапуска. Сохраните токен бота и числовые ID всех каналов, где должно публиковаться сообщение-статус.

Создайте файл токена, содержащий только токен бота, доступный боту для чтения, но не всем пользователям:

```sh
printf '%s\n' 'YOUR_BOT_TOKEN' > /run/secrets/pulsar-discord-token
chmod 600 /run/secrets/pulsar-discord-token
```

В systemd учётные данные имеют имя `token` и читаются из `CREDENTIALS_DIRECTORY/token`. Флагам CLI соответствуют переменные окружения:

- `--token-file` / `TOKEN_FILE` (заменяет путь к systemd-credential)
- `--channel-id` / `CHANNEL_IDS` (повторяйте `--channel-id` или задайте `CHANNEL_IDS` как список числовых ID каналов Discord через запятую; требуется хотя бы один)
- `--game-version` / `GAME_VERSION` (по умолчанию `v1.2.10_1.104`)
- `--proxy` / `PHOTON_PROXY` (необязательный HTTP CONNECT-прокси)
- `--listen-address` / `LISTEN_ADDRESS` (необязательно; HTTP-сервер отключён, пока адрес не задан)

URL прокси имеет вид `http://[user:pass@]host[:port]`; порт по умолчанию — 80. Данные в URL userinfo задают необязательную HTTP Basic-аутентификацию на прокси; учётные данные скрываются в логах, ошибках и диагностике. Если не заданы ни `--proxy`, ни `PHOTON_PROXY`, бот подключается напрямую и не учитывает посторонние переменные окружения прокси. `--proxy` имеет приоритет над `PHOTON_PROXY`.

Бот ведёт по одному сообщению-статусу в каждом настроенном канале и редактирует его на месте в этом канале. После перезапуска он находит существующее сообщение в каждом канале среди закреплённых сообщений этого канала (а если его там нет — среди последних сообщений канала) и оставляет его закреплённым; новое сообщение создаётся только после подтверждённого удаления старого. Каталог состояния не используется. Сбой в одном канале не мешает боту обновлять остальные настроенные каналы.

Бот также устанавливает свой статус в Discord через Gateway по последним опубликованным данным, например `Watching 3 games · 8 players`. `games` — число всех перечисленных игр по регионам с доступными данными; `players` — только живые игроки, без ботов. Если число игроков неизвестно или противоречиво, показывается `? players`. Статус обновляется только после успешной публикации сообщения-статуса. Если данные есть не по всем регионам, к статусу добавляется `· 1 region unavailable` или `· 2 regions unavailable`; если данные недоступны во всех трёх регионах, показывается `Watching PULSAR: Lost Colony · lobby data unavailable`. Presence переподключается автоматически, а проблемы Gateway не останавливают обновление каналов.

Логи пишутся в stderr с уровнем `info` по умолчанию; фильтр можно изменить через `RUST_LOG` (например, `RUST_LOG=debug`). Токен бота, учётные данные прокси и Steam ID не логируются.

### Публичный API комнат

Бот может также предоставлять неаутентифицированный JSON-снимок по `GET /rooms`, если адрес задан через `--listen-address` или `LISTEN_ADDRESS`. По умолчанию HTTP-сервер отключён и не открывает порт, пока адрес явно не указан. Он читает те же последние данные лобби, что и сообщение Discord, не раскрывая учётные данные и Steam ID:

```sh
curl http://127.0.0.1:3000/rooms
```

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

Все три региона всегда перечислены в порядке `au`, `eu`, `us`. `rooms` равно `[]`, если в регионе нет игр, и `null`, если данные недоступны; неизвестные или несогласованные поля равны `null`. Методы, отличные от `GET` и `HEAD`, возвращают `405` с `Allow: GET,HEAD`; `HEAD /rooms` возвращает те же заголовки, что и `GET`, без тела ответа, а остальные пути — `404`. Намеренная привязка к `0.0.0.0:<port>` (или публикация порта через прокси) открывает этот неаутентифицированный endpoint за пределами loopback; при необходимости ограничьте доступ межсетевым экраном или обратным прокси.

### Модуль NixOS

Добавьте репозиторий как локальный flake-вход и включите модуль. `tokenFile` должен быть абсолютным путём вне Nix store; модуль загружает файл как systemd-credential и запускает бота с динамическим пользователем без каталога состояния. `channelIds` — обязательный непустой список числовых ID каналов Discord; в каждом настроенном канале бот ведёт отдельное закреплённое сообщение-статус. `services.pulsar-lobby-bot.proxy` не должен содержать учётных данных и символа `@`, поскольку окружение юнита доступно всем на чтение; URL прокси с аутентификацией передавайте только через `--proxy` или `PHOTON_PROXY`:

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
            # proxy = "http://proxy.example:3128"; # необязательно; null — напрямую
            # listenAddress = "127.0.0.1:3000"; # null (по умолчанию) отключает неаутентифицированный API; 0.0.0.0:<port> открывает его
          };
        }
      ];
    };
  };
}
```
