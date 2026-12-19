use std::{
    fmt, io,
    net::{TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use thiserror::Error;
use tracing::{info, warn};
use tungstenite::{
    Error as WsError, HandshakeError, client_tls_with_config,
    http::Uri,
    protocol::{Message, WebSocket},
    stream::MaybeTlsStream,
};

const GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HELLO_TIMEOUT: Duration = Duration::from_secs(8);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const STABLE_CONNECTION: Duration = Duration::from_secs(30);

const OP_DISPATCH: u64 = 0;
const OP_HEARTBEAT: u64 = 1;
const OP_IDENTIFY: u64 = 2;
const OP_PRESENCE_UPDATE: u64 = 3;
const OP_RECONNECT: u64 = 7;
const OP_INVALID_SESSION: u64 = 9;
const OP_HELLO: u64 = 10;
const OP_HEARTBEAT_ACK: u64 = 11;

const ACTIVITY_WATCHING: u64 = 3;

type PresenceResult<T> = Result<T, PresenceError>;

#[derive(Clone)]
pub(crate) struct DesiredActivity(Arc<Mutex<Option<String>>>);

impl DesiredActivity {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    pub(crate) fn set(&self, activity: String) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(activity);
    }

    fn get(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Token(String);

impl Token {
    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

#[derive(Debug, Error)]
enum PresenceError {
    #[error("invalid Discord Gateway URL: {reason}")]
    InvalidUrl { reason: &'static str },
    #[error("could not connect to Discord Gateway at {host}:{port}: {source}")]
    Connect {
        host: String,
        port: u16,
        #[source]
        source: io::Error,
    },
    #[error("Discord Gateway WebSocket handshake failed: {source}")]
    Handshake {
        #[source]
        source: WsError,
    },
    #[error("Discord Gateway I/O error: {source}")]
    Io {
        #[source]
        source: io::Error,
    },
    #[error("Discord Gateway WebSocket error: {source}")]
    WebSocket {
        #[source]
        source: WsError,
    },
    #[error("Discord Gateway connection closed")]
    Disconnected,
    #[error("Discord Gateway protocol error: {reason}")]
    Protocol { reason: &'static str },
    #[error("Discord Gateway Hello timed out")]
    HelloTimeout,
    #[error("Discord Gateway heartbeat ACK was not received")]
    MissedAck,
    #[error("Discord Gateway requested reconnect")]
    ReconnectRequested,
    #[error("Discord Gateway invalidated the session")]
    InvalidSession,
}

pub(crate) fn spawn(token: String, desired: DesiredActivity) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("discord-presence".to_owned())
        .spawn(move || {
            let token = Token(token);
            run(&token, &desired);
        })
}

fn run(token: &Token, desired: &DesiredActivity) {
    let mut backoff = MIN_BACKOFF;
    loop {
        let connected_for = match GatewaySession::connect(token) {
            Ok(mut session) => {
                info!("Discord Gateway connected");
                let started = Instant::now();
                let error = match session.run(desired) {
                    Ok(()) => PresenceError::Disconnected,
                    Err(error) => error,
                };
                let session_duration = started.elapsed();
                warn!(
                    error = %error,
                    connected_secs = session_duration.as_secs(),
                    "Discord Gateway presence session ended; reconnecting"
                );
                session.close();
                Some(session_duration)
            }
            Err(error) => {
                warn!(error = %error, "Discord Gateway connection failed; retrying");
                None
            }
        };
        let delay = retry_delay(backoff, connected_for);
        info!(
            delay_secs = delay.as_secs(),
            "waiting to reconnect Discord Gateway"
        );
        thread::sleep(delay);
        backoff = next_backoff(delay);
    }
}

fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(MAX_BACKOFF)
}

fn retry_delay(backoff: Duration, connected_for: Option<Duration>) -> Duration {
    if connected_for.is_some_and(|duration| duration >= STABLE_CONNECTION) {
        MIN_BACKOFF
    } else {
        backoff
    }
}

struct GatewaySession {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    sequence: Option<u64>,
    hello_interval: Duration,
    next_heartbeat: Instant,
    awaiting_ack: bool,
    ready: bool,
    last_presence: Option<String>,
}

impl GatewaySession {
    fn connect(token: &Token) -> PresenceResult<Self> {
        let uri: Uri = GATEWAY_URL.parse().map_err(|_| PresenceError::InvalidUrl {
            reason: "malformed URI",
        })?;
        if uri.scheme_str() != Some("wss") {
            return Err(PresenceError::InvalidUrl {
                reason: "expected wss:// URL",
            });
        }
        let host = uri
            .host()
            .ok_or(PresenceError::InvalidUrl {
                reason: "missing host",
            })?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = uri.port_u16().unwrap_or(443);
        let connect_error = |source: io::Error| PresenceError::Connect {
            host: host.clone(),
            port,
            source,
        };
        let tcp = connect_tcp(&host, port, CONNECT_TIMEOUT).map_err(connect_error)?;
        configure_tcp(&tcp, CONNECT_TIMEOUT).map_err(connect_error)?;

        let request = tungstenite::ClientRequestBuilder::new(uri);
        let (mut ws, _) =
            client_tls_with_config(request, tcp, None, None).map_err(|error| match error {
                HandshakeError::Failure(source) => PresenceError::Handshake { source },
                HandshakeError::Interrupted(_) => PresenceError::Protocol {
                    reason: "interrupted WebSocket handshake",
                },
            })?;
        set_read_timeout(ws.get_mut(), Some(POLL_INTERVAL))
            .map_err(|source| PresenceError::Io { source })?;

        let hello_interval = await_hello(&mut ws)?;
        let next_heartbeat =
            Instant::now()
                .checked_add(hello_interval)
                .ok_or(PresenceError::Protocol {
                    reason: "heartbeat schedule overflow",
                })?;
        let mut session = Self {
            ws,
            sequence: None,
            hello_interval,
            next_heartbeat,
            awaiting_ack: false,
            ready: false,
            last_presence: None,
        };
        session.send_identify(token)?;
        Ok(session)
    }

    fn run(&mut self, desired: &DesiredActivity) -> PresenceResult<()> {
        loop {
            self.sync_presence(desired)?;

            let now = Instant::now();
            if now >= self.next_heartbeat {
                if self.awaiting_ack {
                    return Err(PresenceError::MissedAck);
                }
                self.send_heartbeat()?;
                self.reschedule_heartbeat(now)?;
            }

            if let Some(message) = read_message(&mut self.ws)? {
                self.handle_message(message)?;
            }
        }
    }

    fn handle_message(&mut self, message: Message) -> PresenceResult<()> {
        match message {
            Message::Text(text) => self.handle_text(text.as_str()),
            Message::Binary(_) => Err(PresenceError::Protocol {
                reason: "unexpected binary Gateway payload",
            }),
            Message::Ping(_) | Message::Pong(_) => {
                let _ = self.ws.flush();
                Ok(())
            }
            Message::Close(_) => Err(PresenceError::Disconnected),
            Message::Frame(_) => Ok(()),
        }
    }

    fn handle_text(&mut self, text: &str) -> PresenceResult<()> {
        let payload: Value = serde_json::from_str(text).map_err(|_| PresenceError::Protocol {
            reason: "malformed Gateway JSON",
        })?;
        if let Some(sequence) = payload.get("s").and_then(Value::as_u64) {
            self.sequence = Some(sequence);
        }
        let op = payload
            .get("op")
            .and_then(Value::as_u64)
            .ok_or(PresenceError::Protocol {
                reason: "missing Gateway opcode",
            })?;
        match op {
            OP_DISPATCH => {
                if payload.get("t").and_then(Value::as_str) == Some("READY") {
                    if !self.ready {
                        info!("Discord Gateway ready");
                    }
                    self.ready = true;
                }
                Ok(())
            }
            OP_HEARTBEAT => {
                self.send_heartbeat()?;
                self.reschedule_heartbeat(Instant::now())
            }
            OP_RECONNECT => Err(PresenceError::ReconnectRequested),
            OP_INVALID_SESSION => Err(PresenceError::InvalidSession),
            OP_HEARTBEAT_ACK => {
                self.awaiting_ack = false;
                Ok(())
            }
            _ => Err(PresenceError::Protocol {
                reason: "unexpected Gateway opcode",
            }),
        }
    }

    fn send_identify(&mut self, token: &Token) -> PresenceResult<()> {
        let payload = identify_payload(token);
        self.send_json(&payload)
    }

    fn send_heartbeat(&mut self) -> PresenceResult<()> {
        let payload = heartbeat_payload(self.sequence);
        self.send_json(&payload)?;
        self.awaiting_ack = true;
        Ok(())
    }

    fn reschedule_heartbeat(&mut self, now: Instant) -> PresenceResult<()> {
        self.next_heartbeat =
            now.checked_add(self.hello_interval)
                .ok_or(PresenceError::Protocol {
                    reason: "heartbeat schedule overflow",
                })?;
        Ok(())
    }

    fn sync_presence(&mut self, desired: &DesiredActivity) -> PresenceResult<()> {
        let Some(activity) = desired.get() else {
            return Ok(());
        };
        if !self.ready {
            return Ok(());
        }
        if self.last_presence.as_deref() == Some(activity.as_str()) {
            return Ok(());
        }
        let payload = presence_update_payload(&activity);
        self.send_json(&payload)?;
        self.last_presence = Some(activity);
        Ok(())
    }

    fn send_json(&mut self, payload: &Value) -> PresenceResult<()> {
        let text = serde_json::to_string(payload).map_err(|_| PresenceError::Protocol {
            reason: "could not serialize Gateway payload",
        })?;
        self.ws.send(Message::text(text)).map_err(map_ws_error)?;
        self.ws.flush().map_err(map_ws_error)?;
        Ok(())
    }

    fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

fn identify_payload(token: &Token) -> Value {
    json!({
        "op": OP_IDENTIFY,
        "d": {
            "token": token.expose(),
            "intents": 0,
            "properties": {
                "os": "linux",
                "browser": "pulsar-lobby-bot",
                "device": "pulsar-lobby-bot"
            }
        }
    })
}

fn presence_update_payload(activity: &str) -> Value {
    json!({
        "op": OP_PRESENCE_UPDATE,
        "d": {
            "since": null,
            "activities": [{
                "name": activity,
                "type": ACTIVITY_WATCHING
            }],
            "status": "online",
            "afk": false
        }
    })
}

fn heartbeat_payload(sequence: Option<u64>) -> Value {
    json!({
        "op": OP_HEARTBEAT,
        "d": sequence
    })
}

fn parse_hello(value: &Value) -> PresenceResult<Duration> {
    if value.get("op").and_then(Value::as_u64) != Some(OP_HELLO) {
        return Err(PresenceError::Protocol {
            reason: "expected Hello opcode",
        });
    }
    let interval_ms = value
        .get("d")
        .and_then(|data| data.get("heartbeat_interval"))
        .and_then(Value::as_u64)
        .filter(|&interval| interval > 0)
        .ok_or(PresenceError::Protocol {
            reason: "invalid Hello heartbeat_interval",
        })?;
    Ok(Duration::from_millis(interval_ms))
}

fn await_hello(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>) -> PresenceResult<Duration> {
    let deadline = Instant::now()
        .checked_add(HELLO_TIMEOUT)
        .ok_or(PresenceError::HelloTimeout)?;
    loop {
        if Instant::now() >= deadline {
            return Err(PresenceError::HelloTimeout);
        }
        match read_message(ws)? {
            Some(Message::Text(text)) => {
                let value: Value =
                    serde_json::from_str(text.as_str()).map_err(|_| PresenceError::Protocol {
                        reason: "malformed Gateway JSON",
                    })?;
                return parse_hello(&value);
            }
            Some(Message::Binary(_)) => {
                return Err(PresenceError::Protocol {
                    reason: "unexpected binary Gateway payload",
                });
            }
            Some(Message::Ping(_) | Message::Pong(_)) => {
                let _ = ws.flush();
            }
            Some(Message::Close(_)) => return Err(PresenceError::Disconnected),
            Some(Message::Frame(_)) | None => {}
        }
    }
}

fn read_message(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>) -> PresenceResult<Option<Message>> {
    match ws.read() {
        Ok(message) => Ok(Some(message)),
        Err(WsError::Io(error)) if is_read_timeout(&error) => Ok(None),
        Err(error) => Err(map_ws_error(error)),
    }
}

fn map_ws_error(error: WsError) -> PresenceError {
    match error {
        WsError::ConnectionClosed | WsError::AlreadyClosed => PresenceError::Disconnected,
        other => PresenceError::WebSocket { source: other },
    }
}

fn is_read_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn set_read_timeout(
    stream: &mut MaybeTlsStream<TcpStream>,
    timeout: Option<Duration>,
) -> io::Result<()> {
    match stream {
        MaybeTlsStream::Plain(tcp) => tcp.set_read_timeout(timeout),
        MaybeTlsStream::Rustls(tls) => tls.sock.set_read_timeout(timeout),
        _ => Ok(()),
    }
}

fn connect_tcp(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let addresses = (host, port).to_socket_addrs()?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "connect timeout overflow"))?;
    let mut last_error = None;
    for address in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_error = Some(io::Error::new(io::ErrorKind::TimedOut, "connect timed out"));
            break;
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{host}:{port}: no addresses resolved"),
        )
    }))
}

fn configure_tcp(stream: &TcpStream, timeout: Duration) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_payload_has_intents_zero_token_and_properties() {
        let token = Token("secret-token".to_owned());
        let payload = identify_payload(&token);
        assert_eq!(payload["op"], OP_IDENTIFY);
        assert_eq!(payload["d"]["intents"], 0);
        assert_eq!(payload["d"]["token"], "secret-token");
        assert_eq!(
            payload["d"]["properties"],
            json!({"os": "linux", "browser": "pulsar-lobby-bot", "device": "pulsar-lobby-bot"})
        );
        assert_eq!(payload["d"].as_object().unwrap().len(), 3);
    }

    #[test]
    fn token_debug_is_redacted() {
        let token = Token("super-secret-token".to_owned());
        let debug = format!("{token:?}");
        assert!(!debug.contains("super-secret-token"));
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn presence_update_payload_has_watching_activity_shape() {
        let payload = presence_update_payload("3 games · 8 players");
        assert_eq!(payload["op"], OP_PRESENCE_UPDATE);
        assert_eq!(payload["d"]["since"], Value::Null);
        assert_eq!(payload["d"]["status"], "online");
        assert_eq!(payload["d"]["afk"], false);
        let activities = payload["d"]["activities"].as_array().unwrap();
        assert_eq!(activities.len(), 1);
        assert_eq!(activities[0]["name"], "3 games · 8 players");
        assert_eq!(activities[0]["type"], 3);
    }

    #[test]
    fn heartbeat_payload_tracks_sequence_or_null() {
        assert_eq!(heartbeat_payload(Some(42)), json!({"op": 1, "d": 42}));
        assert_eq!(heartbeat_payload(None), json!({"op": 1, "d": null}));
    }

    #[test]
    fn hello_interval_parses_and_validates() {
        let hello = json!({"op": 10, "d": {"heartbeat_interval": 41250}});
        assert_eq!(parse_hello(&hello).unwrap(), Duration::from_millis(41250));

        for invalid in [
            json!({"op": 10, "d": {"heartbeat_interval": 0}}),
            json!({"op": 10, "d": {"heartbeat_interval": -1}}),
            json!({"op": 10, "d": {"heartbeat_interval": "41250"}}),
            json!({"op": 10, "d": {"heartbeat_interval": 1.5}}),
            json!({"op": 10, "d": {}}),
            json!({"op": 10}),
            json!({"op": 11, "d": {"heartbeat_interval": 41250}}),
        ] {
            assert!(
                matches!(parse_hello(&invalid), Err(PresenceError::Protocol { .. })),
                "accepted invalid Hello payload {invalid}"
            );
        }
    }

    #[test]
    fn reconnect_backoff_doubles_caps_and_resets_after_stable_connection() {
        let mut backoff = MIN_BACKOFF;
        let mut delays = Vec::new();
        for _ in 0..6 {
            delays.push(backoff);
            backoff = next_backoff(backoff);
        }
        assert_eq!(
            delays,
            vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(16),
                Duration::from_secs(30),
            ]
        );
        assert_eq!(next_backoff(MAX_BACKOFF), MAX_BACKOFF);
        assert_eq!(
            retry_delay(Duration::from_secs(30), Some(STABLE_CONNECTION)),
            MIN_BACKOFF
        );
        assert_eq!(
            retry_delay(Duration::from_secs(30), Some(Duration::from_millis(29_999))),
            Duration::from_secs(30)
        );
        assert_eq!(
            retry_delay(Duration::from_secs(30), None),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn desired_activity_starts_unset_and_shares_latest_value() {
        let desired = DesiredActivity::new();
        let clone = desired.clone();
        assert_eq!(desired.get(), None);
        clone.set("second".to_owned());
        assert_eq!(desired.get(), Some("second".to_owned()));
        assert_eq!(clone.get(), Some("second".to_owned()));
        desired.set("third".to_owned());
        assert_eq!(clone.get(), Some("third".to_owned()));
    }

    #[test]
    fn protocol_errors_and_logs_do_not_expose_token() {
        let token = Token("never-log-me".to_owned());
        let error = parse_hello(&json!({"op": 10, "d": {"heartbeat_interval": 0}})).unwrap_err();
        let rendered = format!("{error} {error:?} token={token:?}");
        assert!(!rendered.contains("never-log-me"));
    }
}
