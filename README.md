# PULSAR: Lost Colony Lobby Bot

![Discord message from the bot](docs/embed-example.png)

## English

The service monitors PULSAR: Lost Colony lobbies and publishes them to a Discord webhook as a single persistent message.

### Build and run

With Nix, enter the development shell or build the package directly:

```sh
nix develop
cargo run --release --locked -- \
  --webhook-url-file /run/secrets/pulsar-discord-webhook \
  --state-directory ./state
```

```sh
nix build
./result/bin/pulsar-lobby-bot \
  --webhook-url-file /run/secrets/pulsar-discord-webhook \
  --state-directory ./state
```

On x86_64-linux, `nix build .#static` produces a fully static binary (`./result/bin/pulsar-lobby-bot`) that does not require a Nix environment or dynamic libraries at runtime.

Without Nix, install Rust and Cargo, then build from the checkout (`cargo build --release --locked`).

Create a webhook credential file readable by the bot but not world-readable:

```sh
printf '%s\n' 'https://discord.com/api/webhooks/...' > /run/secrets/pulsar-discord-webhook
chmod 600 /run/secrets/pulsar-discord-webhook
```

Inside systemd, the credential is read from `CREDENTIALS_DIRECTORY/webhook`. CLI flags correspond to environment variables:

- `--webhook-url-file` / `WEBHOOK_URL_FILE` (overrides the systemd credential path)
- `--game-version` / `GAME_VERSION` (default `v1.2.10_1.104`)
- `--state-directory` / `STATE_DIRECTORY`
- `--proxy` / `PHOTON_PROXY` (optional HTTP CONNECT proxy)
- `--listen-address` / `LISTEN_ADDRESS` (optional; the HTTP server is disabled unless set)

The proxy URL has the form `http://[user:pass@]host[:port]`, with port 80 by default. URL userinfo supplies optional HTTP Basic proxy authentication; credentials are redacted from logs, errors, and diagnostics. When neither `--proxy` nor `PHOTON_PROXY` is set, the bot connects directly and ignores ambient proxy environment variables. `--proxy` takes precedence over `PHOTON_PROXY`.

Logs go to stderr at `info` level by default; set `RUST_LOG` to adjust filtering (for example, `RUST_LOG=debug`).

### Public rooms API

The bot can also serve an unauthenticated JSON snapshot at `GET /rooms` when an address is configured with `--listen-address` or `LISTEN_ADDRESS`. The HTTP server is disabled by default and does not bind any port unless an address is set. It reads the same latest lobby state as the Discord message without exposing credentials or Steam IDs:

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

Add the repository as a local flake input and enable the module. `webhookUrlFile` must be an absolute path outside the Nix store; the module loads it as a systemd credential and runs the bot with a dynamic user and persistent state directory. `services.pulsar-lobby-bot.proxy` must be credential-free and cannot contain `@` because the unit environment is world-readable; supply authenticated proxy URLs only through `--proxy` or `PHOTON_PROXY`:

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
            webhookUrlFile = "/run/secrets/pulsar-discord-webhook";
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

Сервис отслеживает игры PULSAR: Lost Colony и публикует их список в Discord через вебхук одним постоянным сообщением.

### Сборка и запуск

С Nix можно войти в оболочку разработки или сразу собрать пакет:

```sh
nix develop
cargo run --release --locked -- \
  --webhook-url-file /run/secrets/pulsar-discord-webhook \
  --state-directory ./state
```

```sh
nix build
./result/bin/pulsar-lobby-bot \
  --webhook-url-file /run/secrets/pulsar-discord-webhook \
  --state-directory ./state
```

На x86_64-linux команда `nix build .#static` собирает полностью статический бинарный файл (`./result/bin/pulsar-lobby-bot`), которому во время работы не нужны окружение Nix или динамические библиотеки.

Без Nix установите Rust и Cargo и соберите проект из checkout (`cargo build --release --locked`).

Создайте файл с URL вебхука Discord, доступный боту для чтения, но не всем пользователям:

```sh
printf '%s\n' 'https://discord.com/api/webhooks/...' > /run/secrets/pulsar-discord-webhook
chmod 600 /run/secrets/pulsar-discord-webhook
```

В systemd учётные данные читаются из `CREDENTIALS_DIRECTORY/webhook`. Флагам CLI соответствуют переменные окружения:

- `--webhook-url-file` / `WEBHOOK_URL_FILE` (заменяет путь к systemd-credential)
- `--game-version` / `GAME_VERSION` (по умолчанию `v1.2.10_1.104`)
- `--state-directory` / `STATE_DIRECTORY`
- `--proxy` / `PHOTON_PROXY` (необязательный HTTP CONNECT-прокси)
- `--listen-address` / `LISTEN_ADDRESS` (необязательно; HTTP-сервер отключён, пока адрес не задан)

URL прокси имеет вид `http://[user:pass@]host[:port]`; порт по умолчанию — 80. Данные в URL userinfo задают необязательную HTTP Basic-аутентификацию на прокси; учётные данные скрываются в логах, ошибках и диагностике. Если не заданы ни `--proxy`, ни `PHOTON_PROXY`, бот подключается напрямую и не учитывает посторонние переменные окружения прокси. `--proxy` имеет приоритет над `PHOTON_PROXY`.

Логи пишутся в stderr с уровнем `info` по умолчанию; фильтр можно изменить через `RUST_LOG` (например, `RUST_LOG=debug`). URL вебхука, учётные данные прокси и Steam ID не логируются.

### Публичный API комнат

Бот может также предоставлять неаутентифицированный JSON-снимок по `GET /rooms`, если адрес задан через `--listen-address` или `LISTEN_ADDRESS`. По умолчанию HTTP-сервер отключён и не открывает порт, пока адрес явно не указан. Он читает то же последнее состояние лобби, что и сообщение Discord, не раскрывая учётные данные и Steam ID:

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

Добавьте репозиторий как локальный flake-вход и включите модуль. `webhookUrlFile` должен быть абсолютным путём вне Nix store; модуль загружает файл как systemd-credential и запускает бота с динамическим пользователем и постоянным каталогом состояния. `services.pulsar-lobby-bot.proxy` не должен содержать учётных данных и символа `@`, поскольку окружение юнита доступно всем на чтение; URL прокси с аутентификацией передавайте только через `--proxy` или `PHOTON_PROXY`:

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
            webhookUrlFile = "/run/secrets/pulsar-discord-webhook";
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
