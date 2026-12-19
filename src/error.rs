use std::{env::VarError, fmt, io, num::ParseIntError, path::PathBuf};

use crate::lobby::Region;
use miette::Diagnostic;
use reqwest::StatusCode;
use thiserror::Error;

pub type ConfigResult<T> = std::result::Result<T, ConfigError>;
pub type DiscordResult<T> = std::result::Result<T, DiscordError>;
pub type PhotonResult<T> = std::result::Result<T, PhotonError>;

#[derive(Debug, Error, Diagnostic)]
pub enum ConfigError {
    #[error("game version is empty or invalid")]
    #[diagnostic(
        code(config::invalid_game_version),
        help(
            "Set --game-version or GAME_VERSION to the Photon app version advertised by the relay (for example v1.2.10_1.104) using 1 to 255 bytes and no control characters."
        )
    )]
    InvalidGameVersion,

    #[error("token file path is empty")]
    #[diagnostic(
        code(config::empty_token_file),
        help(
            "Set --token-file or TOKEN_FILE to a file path containing the Discord bot token, or omit it to use CREDENTIALS_DIRECTORY/token."
        )
    )]
    EmptyTokenFile,

    #[error("cannot read Discord bot token file at {path}", path = path.display())]
    #[diagnostic(
        code(config::token_file_read),
        help(
            "Create the file referenced by --token-file or TOKEN_FILE containing only the Discord bot token and make it readable by the service."
        )
    )]
    TokenFileRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("environment variable CREDENTIALS_DIRECTORY is missing or unreadable")]
    #[diagnostic(
        code(config::missing_credentials_directory),
        help(
            "Run the bot under systemd with LoadCredential=token:/absolute/path/to/token, or set CREDENTIALS_DIRECTORY to a directory containing a file named token."
        )
    )]
    MissingCredentialsDirectory {
        #[source]
        source: VarError,
    },

    #[error("environment variable CREDENTIALS_DIRECTORY is empty")]
    #[diagnostic(
        code(config::empty_credentials_directory),
        help(
            "Run the bot under systemd with LoadCredential=token:/absolute/path/to/token, or set CREDENTIALS_DIRECTORY to a directory containing a file named token."
        )
    )]
    EmptyCredentialsDirectory,

    #[error("cannot read Discord bot token credential at {path}", path = path.display())]
    #[diagnostic(
        code(config::credential_read),
        help(
            "Create a file named token in CREDENTIALS_DIRECTORY containing only the Discord bot token and make it readable by the service."
        )
    )]
    CredentialRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("Discord bot token credential at {path} is empty", path = path.display())]
    #[diagnostic(
        code(config::empty_credential),
        help("Write the Discord bot token as the only content of the token credential file.")
    )]
    EmptyCredential { path: PathBuf },

    #[error("Discord channel ID is empty or not a positive numeric snowflake")]
    #[diagnostic(
        code(config::invalid_channel_id),
        help(
            "Set --channel-id (repeatable) or CHANNEL_IDS (comma-separated) to numeric Discord channel IDs where the lobby status message should live."
        )
    )]
    InvalidChannelId,

    #[error("environment variable PHOTON_PROXY is not valid Unicode")]
    #[diagnostic(
        code(config::non_unicode_proxy),
        help(
            "Set PHOTON_PROXY to a UTF-8 http://[user:pass@]host[:port] proxy URL, or unset it for a direct connection."
        )
    )]
    NonUnicodeProxy,

    #[error("invalid Photon proxy URL: {source}")]
    #[diagnostic(
        code(config::invalid_proxy),
        help(
            "Set --proxy or PHOTON_PROXY to an http://[user:pass@]host[:port] proxy URL, or unset it for a direct connection."
        )
    )]
    InvalidProxy {
        #[source]
        source: ProxyError,
    },

    #[error("cannot bind public rooms API to {address}")]
    #[diagnostic(
        code(config::bind_listen_address),
        help(
            "Set --listen-address or LISTEN_ADDRESS to a free local address, for example 127.0.0.1:3000, or stop the process using that address."
        )
    )]
    BindListenAddress {
        address: String,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Error)]
pub enum ProxyError {
    #[error("expected http://[user:pass@]host[:port]")]
    Malformed,
    #[error("only http:// proxies are supported")]
    UnsupportedScheme,
    #[error("proxy URL paths are not supported")]
    UnsupportedPath,
    #[error("malformed proxy credentials")]
    MalformedCredentials,
    #[error("invalid proxy host")]
    InvalidHost,
    #[error("invalid proxy port")]
    InvalidPort,
    #[error("malformed percent encoding in proxy URL")]
    MalformedPercentEncoding,
    #[error("failed to write proxy CONNECT request: {source}")]
    WriteRequest {
        #[source]
        source: io::Error,
    },
    #[error("failed to flush proxy CONNECT request: {source}")]
    FlushRequest {
        #[source]
        source: io::Error,
    },
    #[error("failed to read proxy CONNECT response: {source}")]
    ReadResponse {
        #[source]
        source: io::Error,
    },
    #[error("proxy closed the connection during CONNECT")]
    Closed,
    #[error("timed out waiting for proxy CONNECT response")]
    Timeout,
    #[error("proxy CONNECT response headers are too large")]
    ResponseTooLarge,
    #[error("proxy CONNECT response is not valid UTF-8")]
    ResponseNotUtf8,
    #[error("invalid proxy CONNECT response status line")]
    InvalidResponse,
    #[error("proxy CONNECT was rejected with HTTP {status}")]
    Rejected { status: u16 },
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid JSON message: {source}")]
    Json {
        #[source]
        source: serde_json::Error,
    },
    #[error("cannot serialize Photon message: {source}")]
    MessageSerialize {
        #[source]
        source: serde_json::Error,
    },
    #[error("message is not a JSON object")]
    MessageNotObject,
    #[error("odd Photon vals array")]
    OddValsArray,
    #[error("Photon vals is not an array")]
    ValsNotArray,
    #[error("{field} is not an integer")]
    NonIntegerField { field: &'static str },
    #[error("bad Photon frame prefix")]
    BadFramePrefix,
    #[error("unterminated Photon frame length")]
    UnterminatedFrameLength,
    #[error("invalid Photon frame length")]
    InvalidFrameLength,
    #[error("Photon frame length overflow")]
    FrameLengthOverflow,
    #[error("empty Photon frame")]
    EmptyFrame,
    #[error("Photon frame splits a character")]
    FrameSplitsCharacter,
    #[error("Photon frame length exceeds payload")]
    FrameLengthExceedsPayload,
    #[error("event {event} has no room list parameter")]
    MissingRoomList { event: i64 },
    #[error("room list is not an object")]
    RoomListNotObject,
    #[error("room properties are not an object")]
    RoomPropertiesNotObject,
    #[error("room update is not an object")]
    RoomUpdateNotObject,
    #[error("unexpected binary WebSocket message")]
    UnexpectedBinaryMessage,
    #[error("empty Photon greeting")]
    EmptyGreeting,
    #[error("region auth response has no master address")]
    MissingMasterAddress,
    #[error("region auth returned a non-WSS master address")]
    NonWssMaster,
    #[error("interrupted TLS/WebSocket handshake")]
    InterruptedHandshake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    PhotonGreeting,
    PhotonOperation,
    JoinLobbyResponse,
    InitialRoomList,
}

impl fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PhotonGreeting => "Photon greeting",
            Self::PhotonOperation => "Photon operation response",
            Self::JoinLobbyResponse => "join lobby response",
            Self::InitialRoomList => "initial room list event",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordAction {
    ResolveBot,
    ReadPins,
    ReadHistory,
    CreateMessage,
    EditMessage,
    PinMessage,
}

impl fmt::Display for DiscordAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ResolveBot => "resolving the bot user",
            Self::ReadPins => "reading pinned messages",
            Self::ReadHistory => "reading channel history",
            Self::CreateMessage => "creating the lobby message",
            Self::EditMessage => "editing the lobby message",
            Self::PinMessage => "pinning the lobby message",
        })
    }
}

#[derive(Debug, Error, Diagnostic)]
pub enum DiscordError {
    #[error("Discord bot token contains invalid characters")]
    #[diagnostic(
        code(discord::invalid_token),
        help(
            "Write only the Discord bot token to the token credential file, with no extra whitespace or control characters, then restart the service."
        )
    )]
    InvalidToken,

    #[error("no Discord channel IDs are configured")]
    #[diagnostic(
        code(discord::no_channels),
        help(
            "Configure at least one --channel-id or CHANNEL_IDS entry, then restart the service."
        )
    )]
    NoChannels,

    #[error("could not initialize the Discord HTTP client")]
    #[diagnostic(
        code(discord::client_init),
        help(
            "Check the system TLS configuration and available resources, then restart the service."
        )
    )]
    ClientInit,

    #[error("Discord rejected the bot token: HTTP {status}{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::unauthorized),
        help(
            "Check that the bot token is valid, belongs to the intended Discord application, and is sent with the Bot prefix, then restart the service."
        )
    )]
    Unauthorized {
        status: StatusCode,
        code: Option<u64>,
    },

    #[error("Discord channel was not found{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::channel_not_found),
        help(
            "Check --channel-id or CHANNEL_IDS and that the bot has access to the channel, then restart the service."
        )
    )]
    ChannelNotFound { code: Option<u64> },

    #[error(
        "Discord denied permission while {action}: HTTP {status}{suffix}",
        suffix = code_suffix(*code)
    )]
    #[diagnostic(
        code(discord::permission_denied),
        help(
            "Grant the bot View Channel, Send Messages, Read Message History, Embed Links, and Manage Messages (needed for pinning) in the target channel, then restart the service."
        )
    )]
    PermissionDenied {
        action: DiscordAction,
        status: StatusCode,
        code: Option<u64>,
    },

    #[error(
        "Discord rejected request while {action}: HTTP {status}{suffix}",
        suffix = code_suffix(*code)
    )]
    #[diagnostic(
        code(discord::recovery_rejected),
        help(
            "Verify that the bot can view the target channel and read its message history, then restart the service."
        )
    )]
    RecoveryRejected {
        action: DiscordAction,
        status: StatusCode,
        code: Option<u64>,
    },

    #[error(
        "Discord rejected message creation: HTTP {status}{suffix}",
        suffix = code_suffix(*code)
    )]
    #[diagnostic(
        code(discord::message_rejected),
        help(
            "Check that the bot can send messages and embed links in the target channel, then restart the service."
        )
    )]
    MessageRejected {
        status: StatusCode,
        code: Option<u64>,
    },

    #[error(
        "Discord rejected pinning the lobby message: HTTP {status}{suffix}",
        suffix = code_suffix(*code)
    )]
    #[diagnostic(
        code(discord::pin_rejected),
        help(
            "Check that the bot has Manage Messages permission in the target channel and that the message still exists, then restart the service."
        )
    )]
    PinRejected {
        status: StatusCode,
        code: Option<u64>,
    },

    #[error("Discord rejected message edit: HTTP 404{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::edit_not_found),
        help(
            "Verify that the bot can edit the stored lobby message and that the channel is accessible, then restart the service."
        )
    )]
    EditNotFound { code: Option<u64> },

    #[error(
        "Discord rejected message edit: HTTP {status}{suffix}",
        suffix = code_suffix(*code)
    )]
    #[diagnostic(
        code(discord::edit_rejected),
        help(
            "Verify that the bot can edit its message in the Discord channel, then restart the service."
        )
    )]
    EditRejected {
        status: StatusCode,
        code: Option<u64>,
    },

    #[error("Discord retries exhausted while {action}")]
    #[diagnostic(
        code(discord::retry_exhausted),
        help(
            "Check network access to discord.com and Discord service status, then restart the service."
        )
    )]
    RetryExhausted { action: DiscordAction },

    #[error("Discord returned an unexpected response while {action}: expected {expected}")]
    #[diagnostic(
        code(discord::unexpected_response),
        help(
            "Check network access to discord.com and whether a proxy is modifying API responses, then restart the service."
        )
    )]
    UnexpectedResponse {
        action: DiscordAction,
        expected: &'static str,
    },

    #[error("could not read Discord response body")]
    #[diagnostic(
        code(discord::response_read),
        help("Check network access to discord.com and restart the service.")
    )]
    ResponseRead,

    #[error("Discord response was not valid JSON")]
    #[diagnostic(
        code(discord::response_json),
        help("Check network access to discord.com and restart the service.")
    )]
    InvalidJson {
        #[source]
        source: serde_json::Error,
    },

    #[error("Discord response did not include a message ID")]
    #[diagnostic(
        code(discord::missing_message_id),
        help(
            "Check that the bot can create messages in the target channel, then restart the service."
        )
    )]
    MissingMessageId,

    #[error("Discord response included an invalid message ID")]
    #[diagnostic(
        code(discord::invalid_message_id),
        help(
            "Check that the bot can create messages in the target channel, then restart the service."
        )
    )]
    InvalidMessageId {
        #[source]
        source: ParseIntError,
    },

    #[error("Discord bot user response did not include a user ID")]
    #[diagnostic(
        code(discord::missing_bot_user_id),
        help("Check network access to discord.com and the bot token, then restart the service.")
    )]
    MissingBotUserId,

    #[error("Discord bot user response included an invalid user ID")]
    #[diagnostic(
        code(discord::invalid_bot_user_id),
        help("Check network access to discord.com and the bot token, then restart the service.")
    )]
    InvalidBotUserId {
        #[source]
        source: ParseIntError,
    },
}

#[derive(Debug, Error, Diagnostic)]
pub enum PhotonError {
    #[error("invalid Photon WebSocket URL: {reason}")]
    #[diagnostic(
        code(photon::invalid_url),
        help(
            "Check the Photon service configuration and network; the service will retry automatically."
        )
    )]
    InvalidUrl { reason: &'static str },
    #[error("Photon connection I/O error: {source}")]
    #[diagnostic(
        code(photon::io),
        help(
            "Check network access to Photon servers and any configured proxy; the service will retry automatically."
        )
    )]
    Io {
        #[source]
        source: io::Error,
    },
    #[error("Photon WebSocket error: {source}")]
    #[diagnostic(
        code(photon::websocket),
        help(
            "Check network connectivity and any configured proxy; the service will retry automatically."
        )
    )]
    WebSocket {
        #[source]
        source: tungstenite::Error,
    },
    #[error("Photon protocol error: {source}")]
    #[diagnostic(
        code(photon::protocol),
        help(
            "Check that the Photon app version is current and that the network is not modifying traffic; the service will retry automatically."
        )
    )]
    Protocol {
        #[source]
        source: ProtocolError,
    },
    #[error("Photon proxy error: {source}")]
    #[diagnostic(
        code(photon::proxy),
        help(
            "Check --proxy or PHOTON_PROXY and that the HTTP CONNECT proxy allows connections to Photon servers; the service will retry automatically."
        )
    )]
    Proxy {
        #[source]
        source: ProxyError,
    },
    #[error("Photon operation {op} failed ({code}{suffix})", suffix = message_suffix(message.as_deref()))]
    #[diagnostic(
        code(photon::operation_failed),
        help(
            "Check that the Photon app version is current; the service will retry automatically."
        )
    )]
    OperationFailed {
        op: i64,
        code: i64,
        message: Option<String>,
    },
    #[error("timed out waiting for {stage}")]
    #[diagnostic(
        code(photon::timeout),
        help(
            "Check network connectivity and any configured proxy; the service will retry automatically."
        )
    )]
    Timeout { stage: TimeoutStage },
    #[error("Photon connection closed")]
    #[diagnostic(
        code(photon::disconnected),
        help(
            "Check network connectivity and any configured proxy; the service will retry automatically."
        )
    )]
    Disconnected,
    #[error("Photon server did not accept the Json WebSocket subprotocol (HTTP {status})")]
    #[diagnostic(
        code(photon::subprotocol),
        help(
            "Check whether a proxy is modifying WebSocket headers; the service will retry automatically."
        )
    )]
    SubprotocolNotAccepted { status: u16 },
    #[error("cannot start Photon task for {region}")]
    #[diagnostic(
        code(photon::spawn),
        help("Check process and thread limits and available resources, then restart the service.")
    )]
    Spawn {
        region: Region,
        #[source]
        source: io::Error,
    },
}

impl From<io::Error> for PhotonError {
    fn from(source: io::Error) -> Self {
        Self::Io { source }
    }
}

impl From<ProxyError> for PhotonError {
    fn from(source: ProxyError) -> Self {
        Self::Proxy { source }
    }
}

impl From<ProtocolError> for PhotonError {
    fn from(source: ProtocolError) -> Self {
        Self::Protocol { source }
    }
}

fn message_suffix(message: Option<&str>) -> String {
    message
        .filter(|message| !message.is_empty())
        .map_or_else(String::new, |message| format!(": {message}"))
}

fn code_suffix(code: Option<u64>) -> String {
    code.map_or_else(String::new, |code| format!(" (code {code})"))
}
