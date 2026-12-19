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

    #[error("state directory path is empty")]
    #[diagnostic(
        code(config::empty_state_directory),
        help(
            "Set --state-directory or STATE_DIRECTORY to a writable directory path for the bot's message state."
        )
    )]
    EmptyStateDirectory,

    #[error("webhook URL file path is empty")]
    #[diagnostic(
        code(config::empty_webhook_url_file),
        help(
            "Set --webhook-url-file or WEBHOOK_URL_FILE to a file path containing the Discord webhook URL, or omit it to use CREDENTIALS_DIRECTORY/webhook."
        )
    )]
    EmptyWebhookUrlFile,

    #[error("cannot read Discord webhook URL file at {path}", path = path.display())]
    #[diagnostic(
        code(config::webhook_file_read),
        help(
            "Create the file referenced by --webhook-url-file or WEBHOOK_URL_FILE containing only the Discord webhook URL and make it readable by the service."
        )
    )]
    WebhookFileRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("environment variable CREDENTIALS_DIRECTORY is missing or unreadable")]
    #[diagnostic(
        code(config::missing_credentials_directory),
        help(
            "Run the bot under systemd with LoadCredential=webhook:/absolute/path/to/webhook-url, or set CREDENTIALS_DIRECTORY to a directory containing a file named webhook."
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
            "Run the bot under systemd with LoadCredential=webhook:/absolute/path/to/webhook-url, or set CREDENTIALS_DIRECTORY to a directory containing a file named webhook."
        )
    )]
    EmptyCredentialsDirectory,
    #[error("cannot read Discord webhook credential at {path}", path = path.display())]
    #[diagnostic(
        code(config::credential_read),
        help(
            "Create a file named webhook in CREDENTIALS_DIRECTORY containing only the Discord webhook URL and make it readable by the service."
        )
    )]
    CredentialRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("Discord webhook credential at {path} is empty", path = path.display())]
    #[diagnostic(
        code(config::empty_credential),
        help(
            "Write the Discord webhook URL as the only content of the webhook credential file, for example https://discord.com/api/webhooks/ID/TOKEN."
        )
    )]
    EmptyCredential { path: PathBuf },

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

#[derive(Debug, Error, Diagnostic)]
pub enum DiscordError {
    #[error("Discord webhook credential is not a valid webhook URL")]
    #[diagnostic(
        code(discord::invalid_webhook),
        help(
            "Set the webhook credential to the full Discord webhook URL, for example https://discord.com/api/webhooks/<webhook-id>/<webhook-token>."
        )
    )]
    InvalidWebhook,

    #[error("could not initialize the Discord HTTP client")]
    #[diagnostic(
        code(discord::client_init),
        help(
            "Check the system TLS configuration and available resources, then restart the service."
        )
    )]
    ClientInit,

    #[error("cannot read Discord message state at {path}", path = path.display())]
    #[diagnostic(
        code(discord::state_read),
        help(
            "Check that the service can read the state directory and that the state file is accessible, then restart the service."
        )
    )]
    StateRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("cannot parse Discord message state at {path}", path = path.display())]
    #[diagnostic(
        code(discord::state_parse),
        help(
            "Fix the JSON in the state file or delete it so the bot can start with fresh Discord message state, then restart the service."
        )
    )]
    StateParse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("{context}")]
    #[diagnostic(
        code(discord::state_io),
        help(
            "Check that the service can write to the state directory and that disk space is available, then restart the service."
        )
    )]
    StateIo {
        context: String,
        #[source]
        source: io::Error,
    },

    #[error("cannot serialize Discord message state")]
    #[diagnostic(
        code(discord::state_serialize),
        help("Restart the service; if this persists, report a bug in the bot package.")
    )]
    StateSerialize {
        #[source]
        source: serde_json::Error,
    },

    #[error("Discord message state path {path} has no parent directory", path = path.display())]
    #[diagnostic(
        code(discord::state_path_has_no_parent),
        help(
            "Set --state-directory or STATE_DIRECTORY to a directory path and restart the service."
        )
    )]
    StatePathHasNoParent { path: PathBuf },

    #[error(
        "Discord webhook creation outcome is unknown; refusing to retry to avoid duplicate messages"
    )]
    #[diagnostic(
        code(discord::pending_outcome_unknown),
        help(
            "Check the Discord channel for the webhook post. If it exists, set {path} to {{\"status\":\"published\",\"message_id\":<numeric message ID>}}; otherwise set it to {{\"status\":\"new\"}}. Then restart the service.",
            path = path.display()
        )
    )]
    PendingOutcomeUnknown { path: PathBuf },

    #[error("Discord rejected webhook message creation: HTTP {status}{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::webhook_unauthorized),
        help(
            "Discord refused the webhook credential. Recreate the channel webhook, write its URL to the webhook credential file, and restart the service."
        )
    )]
    WebhookUnauthorized {
        status: StatusCode,
        code: Option<u64>,
    },

    #[error("Discord rejected webhook message creation: HTTP 404{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::webhook_not_found),
        help(
            "Discord could not find that webhook. Verify the webhook URL in the credential file belongs to an existing channel webhook, then restart the service."
        )
    )]
    WebhookNotFound { code: Option<u64> },

    #[error("Discord rejected webhook message creation: HTTP {status}{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::message_rejected),
        help(
            "Discord rejected the webhook message creation request. Check that the webhook is still enabled for the target channel and that the bot can post there, then restart the service."
        )
    )]
    MessageRejected {
        status: StatusCode,
        code: Option<u64>,
    },

    #[error("Discord webhook edit failed: HTTP 404{suffix}; not recreating message", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::edit_not_found),
        help(
            "Check that the webhook still points to the expected Discord channel, or update the saved state file to match the message the bot should edit, then restart the service. The bot did not create a duplicate message."
        )
    )]
    EditNotFound { code: Option<u64> },

    #[error("Discord webhook edit failed: HTTP {status}{suffix}", suffix = code_suffix(*code))]
    #[diagnostic(
        code(discord::edit_rejected),
        help(
            "Verify that the webhook still exists and can edit its message in the Discord channel, then restart the service."
        )
    )]
    EditRejected {
        status: StatusCode,
        code: Option<u64>,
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
            "Check that the webhook can create messages in the target channel, then restart the service."
        )
    )]
    MissingMessageId,

    #[error("Discord response included an invalid message ID")]
    #[diagnostic(
        code(discord::invalid_message_id),
        help(
            "Check that the webhook can create messages in the target channel, then restart the service."
        )
    )]
    InvalidMessageId {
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
