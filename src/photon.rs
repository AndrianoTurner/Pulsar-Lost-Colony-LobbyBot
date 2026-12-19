use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    thread,
    time::{Duration, Instant},
};

use base64::Engine as _;
use tokio::sync::watch;
use tracing::{debug, info, warn};

use serde_json::{Map, Value, json};
use tungstenite::{
    Error as WsError, HandshakeError, client_tls_with_config,
    http::Uri,
    protocol::{Message, WebSocket},
    stream::MaybeTlsStream,
};

use crate::{
    error::{PhotonError, PhotonResult, ProtocolError, ProxyError, TimeoutStage},
    lobby::{Lobby, Region, Room, Snapshot},
};

const APP_ID: &str = "6246645a-91a6-4580-b5bd-64d6b8fc6875";
pub(crate) const DEFAULT_APP_VERSION: &str = "v1.2.10_1.104";
const LIB_VERSION: &str = "6.0.4";
const NAME_SERVER: &str = "wss://ns.photonengine.io";
const SUBPROTOCOL: &str = "Json";

const OP_AUTHENTICATE: i64 = 230;
const OP_JOIN_LOBBY: i64 = 229;
const PARAM_APP_ID: i64 = 224;
const PARAM_APP_VERSION: i64 = 220;
const PARAM_REGION: i64 = 210;
const PARAM_ADDRESS: i64 = 230;
const PARAM_SECRET: i64 = 221;
const PARAM_GAME_LIST: i64 = 222;
const EVENT_GAME_LIST: i64 = 230;
const EVENT_GAME_LIST_UPDATE: i64 = 229;
const PROP_MAX_PLAYERS: i64 = 255;
const PROP_PLAYER_COUNT: i64 = 252;
const PROP_REMOVED: i64 = 251;
const PROP_CURRENT_PLAYERS_AND_BOTS: &str = "CurrentPlayersPlusBots";
const PROP_SHIP_TYPE: &str = "Ship_Type";
const PROP_PRIVATE: &str = "Private";
const PROP_STEAM_SERVER_ID: &str = "SteamServerID";

const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const STABLE_CONNECTION: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct ProxyConfig {
    host: String,
    port: u16,
    credentials: Option<Vec<u8>>,
}

impl ProxyConfig {
    fn parse(raw: &str) -> Result<Self, ProxyError> {
        let raw = raw.trim();
        let (scheme, rest) = raw.split_once("://").ok_or(ProxyError::Malformed)?;
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(ProxyError::UnsupportedScheme);
        }
        let authority = match rest.split_once('/') {
            Some((authority, "")) => authority,
            Some(_) => return Err(ProxyError::UnsupportedPath),
            None => rest,
        };
        if authority.is_empty() || authority.contains(['?', '#']) {
            return Err(ProxyError::Malformed);
        }
        let (userinfo, hostport) = match authority.split_once('@') {
            Some((userinfo, hostport)) => {
                if userinfo.is_empty() || hostport.contains('@') {
                    return Err(ProxyError::MalformedCredentials);
                }
                (Some(userinfo), hostport)
            }
            None => (None, authority),
        };
        let (host, port) = parse_host_port(hostport)?;
        let credentials = match userinfo {
            None => None,
            Some(userinfo) => {
                let mut decoded = percent_decode(userinfo)?;
                if !decoded.contains(&b':') {
                    decoded.push(b':');
                }
                Some(decoded)
            }
        };
        Ok(Self {
            host,
            port,
            credentials,
        })
    }
}

impl fmt::Display for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http://{}", host_port(&self.host, self.port))
    }
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field(
                "credentials",
                &self.credentials.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn parse_host_port(authority: &str) -> Result<(String, u16), ProxyError> {
    if authority.is_empty() {
        return Err(ProxyError::InvalidHost);
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or(ProxyError::InvalidHost)?;
        let port = if after.is_empty() {
            80
        } else if let Some(raw) = after.strip_prefix(':') {
            parse_port(raw)?
        } else {
            return Err(ProxyError::InvalidHost);
        };
        (host, port)
    } else {
        if authority.contains(['[', ']']) {
            return Err(ProxyError::InvalidHost);
        }
        let mut parts = authority.split(':');
        let host = parts.next().unwrap_or("");
        let port = match parts.next() {
            Some(raw) => parse_port(raw)?,
            None => 80,
        };
        if parts.next().is_some() {
            return Err(ProxyError::InvalidHost);
        }
        (host, port)
    };
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/')
    {
        return Err(ProxyError::InvalidHost);
    }
    Ok((host.to_owned(), port))
}

fn parse_port(raw: &str) -> Result<u16, ProxyError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProxyError::InvalidPort);
    }
    let port: u16 = raw.parse().map_err(|_| ProxyError::InvalidPort)?;
    if port == 0 {
        return Err(ProxyError::InvalidPort);
    }
    Ok(port)
}

fn percent_decode(raw: &str) -> Result<Vec<u8>, ProxyError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(ProxyError::MalformedPercentEncoding);
            }
            let hi = hex_value(bytes[i + 1])?;
            let lo = hex_value(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Result<u8, ProxyError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(ProxyError::MalformedPercentEncoding),
    }
}

fn host_without_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

fn host_port(host: &str, port: u16) -> String {
    let host = host_without_brackets(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn resolve_proxy(
    cli: Option<&str>,
    env: Option<&str>,
) -> Result<Option<ProxyConfig>, ProxyError> {
    let raw = match cli {
        Some(value) => Some(value),
        None => env.filter(|value| !value.trim().is_empty()),
    };
    raw.map(ProxyConfig::parse).transpose()
}

#[derive(Debug, Clone)]
pub(crate) struct Config {
    app_version: String,
    connect_timeout: Duration,
    response_timeout: Duration,
    poll_timeout: Duration,
    keepalive_interval: Duration,
    proxy: Option<ProxyConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            app_version: DEFAULT_APP_VERSION.to_owned(),
            connect_timeout: Duration::from_secs(8),
            response_timeout: Duration::from_secs(8),
            poll_timeout: Duration::from_millis(200),
            keepalive_interval: Duration::from_secs(3),
            proxy: None,
        }
    }
}

impl Config {
    pub(crate) fn new(app_version: String, proxy: Option<ProxyConfig>) -> Self {
        Self {
            app_version,
            proxy,
            ..Self::default()
        }
    }
}

fn get_prop(props: &Map<String, Value>, code: i64) -> Option<&Value> {
    props.get(code.to_string().as_str())
}

fn room_from_props(name: &str, props: &Map<String, Value>) -> Room {
    fn uint(props: &Map<String, Value>, code: i64) -> Option<u32> {
        get_prop(props, code)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    }

    Room {
        name: name.to_owned(),
        humans: uint(props, PROP_PLAYER_COUNT),
        max: uint(props, PROP_MAX_PLAYERS),
        occupancy: props
            .get(PROP_CURRENT_PLAYERS_AND_BOTS)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        ship: props
            .get(PROP_SHIP_TYPE)
            .and_then(Value::as_str)
            .map(str::to_owned),
        private: props.get(PROP_PRIVATE).and_then(Value::as_bool),
        steam: props.contains_key(PROP_STEAM_SERVER_ID),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PhotonMessage {
    err: Option<i64>,
    res: Option<i64>,
    evt: Option<i64>,
    msg: Option<String>,
    vals: Map<String, Value>,
}

impl PhotonMessage {
    fn parse(json: &str) -> Result<Self, ProtocolError> {
        let value: Value =
            serde_json::from_str(json).map_err(|source| ProtocolError::Json { source })?;
        let obj = value.as_object().ok_or(ProtocolError::MessageNotObject)?;
        let vals = match obj.get("vals") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Array(items)) => {
                if items.len() % 2 != 0 {
                    return Err(ProtocolError::OddValsArray);
                }
                let mut map = Map::new();
                for pair in items.as_chunks::<2>().0 {
                    let key = match &pair[0] {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        other => other.to_string(),
                    };
                    map.insert(key, pair[1].clone());
                }
                map
            }
            Some(_) => return Err(ProtocolError::ValsNotArray),
        };
        Ok(Self {
            err: opt_int(obj, "err")?,
            res: opt_int(obj, "res")?,
            evt: opt_int(obj, "evt")?,
            msg: obj.get("msg").and_then(Value::as_str).map(str::to_owned),
            vals,
        })
    }

    fn val(&self, code: i64) -> Option<&Value> {
        self.vals.get(code.to_string().as_str())
    }

    fn val_str(&self, code: i64) -> Option<&str> {
        self.val(code).and_then(Value::as_str)
    }
}

fn opt_int(obj: &Map<String, Value>, field: &'static str) -> Result<Option<i64>, ProtocolError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or(ProtocolError::NonIntegerField { field }),
        Some(Value::String(s)) => s
            .parse::<i64>()
            .map(Some)
            .map_err(|_| ProtocolError::NonIntegerField { field }),
        Some(_) => Err(ProtocolError::NonIntegerField { field }),
    }
}

fn encode_frame(payload: &str) -> String {
    format!("~m~{}~m~{payload}", payload.encode_utf16().count())
}

fn decode_frames(text: &str) -> Result<Vec<String>, ProtocolError> {
    let mut frames = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let after_prefix = rest
            .strip_prefix("~m~")
            .ok_or(ProtocolError::BadFramePrefix)?;
        let len_end = after_prefix
            .find("~m~")
            .ok_or(ProtocolError::UnterminatedFrameLength)?;
        let len_str = &after_prefix[..len_end];
        if len_str.is_empty() || !len_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ProtocolError::InvalidFrameLength);
        }
        let units: usize = len_str
            .parse()
            .map_err(|_| ProtocolError::FrameLengthOverflow)?;
        if units == 0 {
            return Err(ProtocolError::EmptyFrame);
        }
        let payload_start = &after_prefix[len_end + 3..];
        let mut used_units = 0usize;
        let mut end_byte = 0usize;
        for (idx, ch) in payload_start.char_indices() {
            let width = ch.len_utf16();
            if used_units + width > units {
                return Err(ProtocolError::FrameSplitsCharacter);
            }
            used_units += width;
            end_byte = idx + ch.len_utf8();
            if used_units == units {
                break;
            }
        }
        if used_units != units {
            return Err(ProtocolError::FrameLengthExceedsPayload);
        }
        frames.push(payload_start[..end_byte].to_owned());
        rest = &payload_start[end_byte..];
    }
    Ok(frames)
}

#[derive(Default)]
struct RoomList {
    rooms: BTreeMap<String, Map<String, Value>>,
}

impl RoomList {
    fn replace(&mut self, value: &Value) -> Result<(), ProtocolError> {
        let list = value.as_object().ok_or(ProtocolError::RoomListNotObject)?;
        self.rooms.clear();
        for (name, props) in list {
            let props = props
                .as_object()
                .ok_or(ProtocolError::RoomPropertiesNotObject)?;
            self.rooms.insert(name.clone(), props.clone());
        }
        Ok(())
    }

    fn update(&mut self, value: &Value) -> Result<(), ProtocolError> {
        let list = value
            .as_object()
            .ok_or(ProtocolError::RoomUpdateNotObject)?;
        for (name, props) in list {
            let props = props
                .as_object()
                .ok_or(ProtocolError::RoomPropertiesNotObject)?;
            if get_prop(props, PROP_REMOVED).and_then(Value::as_bool) == Some(true) {
                self.rooms.remove(name);
                continue;
            }
            let entry = self.rooms.entry(name.clone()).or_default();
            for (key, value) in props {
                entry.insert(key.clone(), value.clone());
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> Vec<Room> {
        self.rooms
            .iter()
            .map(|(name, props)| room_from_props(name, props))
            .collect()
    }
}

struct JoinState {
    join_acked: bool,
    initial_list: bool,
    rooms: RoomList,
}

impl JoinState {
    fn new() -> Self {
        Self {
            join_acked: false,
            initial_list: false,
            rooms: RoomList::default(),
        }
    }

    fn ready(&self) -> bool {
        self.join_acked && self.initial_list
    }

    fn handle(&mut self, msg: &PhotonMessage) -> PhotonResult<bool> {
        if let Some(res) = msg.res {
            if res == OP_JOIN_LOBBY {
                if let Some(code) = msg.err.filter(|&code| code != 0) {
                    return Err(PhotonError::OperationFailed {
                        op: res,
                        code,
                        message: msg.msg.clone(),
                    });
                }
                self.join_acked = true;
            }
            return Ok(false);
        }
        if let Some(evt) = msg.evt
            && (evt == EVENT_GAME_LIST || evt == EVENT_GAME_LIST_UPDATE)
        {
            let list = msg
                .val(PARAM_GAME_LIST)
                .ok_or(ProtocolError::MissingRoomList { event: evt })?;
            if evt == EVENT_GAME_LIST {
                self.rooms.replace(list)?;
                self.initial_list = true;
            } else {
                self.rooms.update(list)?;
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn is_read_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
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

fn connect_tcp(host: &str, port: u16, timeout: Duration) -> PhotonResult<TcpStream> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| PhotonError::Io {
            source: io::Error::new(e.kind(), format!("{host}:{port}: {e}")),
        })?;
    let deadline = Instant::now() + timeout;
    let mut last_err = None;
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_err = Some(io::Error::new(io::ErrorKind::TimedOut, "connect timed out"));
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = Some(e),
        }
    }
    Err(match last_err {
        Some(e) => PhotonError::Io {
            source: io::Error::new(e.kind(), format!("{host}:{port}: {e}")),
        },
        None => PhotonError::Io {
            source: io::Error::new(
                io::ErrorKind::NotFound,
                format!("{host}:{port}: no addresses resolved"),
            ),
        },
    })
}

fn configure_tcp(stream: &TcpStream, timeout: Duration) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(())
}

fn proxy_connect(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    proxy: &ProxyConfig,
) -> PhotonResult<()> {
    let authority = host_port(target_host, target_port);
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let Some(credentials) = &proxy.credentials {
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(&base64::engine::general_purpose::STANDARD.encode(credentials));
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|source| ProxyError::WriteRequest { source })?;
    stream
        .flush()
        .map_err(|source| ProxyError::FlushRequest { source })?;

    let mut response = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return Err(ProxyError::Closed.into()),
            Ok(_) => {
                response.push(byte[0]);
                if response.len() > 16 * 1024 {
                    return Err(ProxyError::ResponseTooLarge.into());
                }
                if response.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if is_read_timeout(&e) => return Err(ProxyError::Timeout.into()),
            Err(source) => return Err(ProxyError::ReadResponse { source }.into()),
        }
    }
    let response = std::str::from_utf8(&response).map_err(|_| ProxyError::ResponseNotUtf8)?;
    let status_line = response.lines().next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let status = parts.next().and_then(|code| code.parse::<u16>().ok());
    let Some(status) = status.filter(|_| version.starts_with("HTTP/")) else {
        return Err(ProxyError::InvalidResponse.into());
    };
    if !(200..300).contains(&status) {
        return Err(ProxyError::Rejected { status }.into());
    }
    Ok(())
}

fn map_ws_error(error: WsError) -> PhotonError {
    match error {
        WsError::ConnectionClosed | WsError::AlreadyClosed => PhotonError::Disconnected,
        other => PhotonError::WebSocket { source: other },
    }
}

struct WsSession {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    pending: VecDeque<PhotonMessage>,
    greeted: bool,
    created: Instant,
    last_sent: Instant,
    keepalive_interval: Duration,
}

impl WsSession {
    fn connect(url: &str, config: &Config) -> PhotonResult<Self> {
        let uri: Uri = url.parse().map_err(|_| PhotonError::InvalidUrl {
            reason: "malformed URL",
        })?;
        if uri.scheme_str() != Some("wss") {
            return Err(PhotonError::InvalidUrl {
                reason: "expected wss:// URL",
            });
        }
        let host = host_without_brackets(uri.host().ok_or(PhotonError::InvalidUrl {
            reason: "missing host",
        })?)
        .to_owned();
        let port = uri.port_u16().unwrap_or(443);
        let tcp = if let Some(proxy) = &config.proxy {
            let mut stream = connect_tcp(&proxy.host, proxy.port, config.connect_timeout)?;
            configure_tcp(&stream, config.connect_timeout)?;
            proxy_connect(&mut stream, &host, port, proxy)?;
            stream
        } else {
            let stream = connect_tcp(&host, port, config.connect_timeout)?;
            configure_tcp(&stream, config.connect_timeout)?;
            stream
        };

        let request = tungstenite::ClientRequestBuilder::new(uri).with_sub_protocol(SUBPROTOCOL);
        let (mut ws, response) =
            client_tls_with_config(request, tcp, None, None).map_err(|err| match err {
                HandshakeError::Failure(error) => map_ws_error(error),
                HandshakeError::Interrupted(_) => PhotonError::Protocol {
                    source: ProtocolError::InterruptedHandshake,
                },
            })?;
        let accepted = response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|value| value.to_str().ok());
        if accepted != Some(SUBPROTOCOL) {
            return Err(PhotonError::SubprotocolNotAccepted {
                status: response.status().as_u16(),
            });
        }
        set_read_timeout(ws.get_mut(), Some(config.poll_timeout))?;

        let now = Instant::now();
        let mut session = Self {
            ws,
            pending: VecDeque::new(),
            greeted: false,
            created: now,
            last_sent: now,
            keepalive_interval: config.keepalive_interval,
        };

        let deadline = Instant::now() + config.response_timeout;
        while !session.greeted {
            if Instant::now() >= deadline {
                return Err(PhotonError::Timeout {
                    stage: TimeoutStage::PhotonGreeting,
                });
            }
            match session.ws.read() {
                Ok(Message::Text(text)) => session.ingest_text(text.as_str())?,
                Ok(Message::Binary(_)) => {
                    return Err(ProtocolError::UnexpectedBinaryMessage.into());
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => {
                    let _ = session.ws.flush();
                }
                Ok(Message::Close(_)) => return Err(PhotonError::Disconnected),
                Ok(Message::Frame(_)) => {}
                Err(WsError::Io(error)) if is_read_timeout(&error) => {}
                Err(error) => return Err(map_ws_error(error)),
            }
        }
        Ok(session)
    }

    fn ingest_text(&mut self, text: &str) -> PhotonResult<()> {
        for raw in decode_frames(text)? {
            if let Some(json) = raw.strip_prefix("~j~") {
                self.pending.push_back(PhotonMessage::parse(json)?);
            } else if !self.greeted {
                if raw.trim().is_empty() {
                    return Err(ProtocolError::EmptyGreeting.into());
                }
                self.greeted = true;
            }
        }
        Ok(())
    }

    fn send_frame(&mut self, payload: &str) -> PhotonResult<()> {
        let frame = encode_frame(payload);
        self.ws.send(Message::text(frame)).map_err(map_ws_error)?;
        self.last_sent = Instant::now();
        Ok(())
    }

    fn send_json(&mut self, message: &Value) -> PhotonResult<()> {
        let json = serde_json::to_string(message)
            .map_err(|source| ProtocolError::MessageSerialize { source })?;
        self.send_frame(&format!("~j~{json}"))
    }

    fn send_op(&mut self, op: i64, vals: &[Value]) -> PhotonResult<()> {
        self.send_json(&json!({ "req": op, "vals": vals }))
    }

    fn send_keepalive(&mut self) -> PhotonResult<()> {
        let elapsed_ms = self.created.elapsed().as_millis();
        self.send_json(&json!({ "irq": 1, "vals": [1, elapsed_ms] }))
    }

    fn next_message(&mut self, deadline: Instant) -> PhotonResult<Option<PhotonMessage>> {
        loop {
            if let Some(msg) = self.pending.pop_front() {
                return Ok(Some(msg));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            if self.last_sent.elapsed() >= self.keepalive_interval {
                self.send_keepalive()?;
            }
            match self.ws.read() {
                Ok(Message::Text(text)) => {
                    self.ingest_text(text.as_str())?;
                    if let Some(msg) = self.pending.pop_front() {
                        return Ok(Some(msg));
                    }
                }
                Ok(Message::Binary(_)) => {
                    return Err(ProtocolError::UnexpectedBinaryMessage.into());
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => {
                    let _ = self.ws.flush();
                }
                Ok(Message::Close(_)) => return Err(PhotonError::Disconnected),
                Ok(Message::Frame(_)) => {}
                Err(WsError::Io(error)) if is_read_timeout(&error) => {}
                Err(error) => return Err(map_ws_error(error)),
            }
        }
    }

    fn request(
        &mut self,
        op: i64,
        vals: &[Value],
        timeout: Duration,
    ) -> PhotonResult<PhotonMessage> {
        self.send_op(op, vals)?;
        let deadline = Instant::now() + timeout;
        loop {
            let Some(msg) = self.next_message(deadline)? else {
                return Err(PhotonError::Timeout {
                    stage: TimeoutStage::PhotonOperation,
                });
            };
            if msg.res == Some(op) {
                if let Some(code) = msg.err.filter(|&code| code != 0) {
                    return Err(PhotonError::OperationFailed {
                        op,
                        code,
                        message: msg.msg,
                    });
                }
                return Ok(msg);
            }
        }
    }

    fn close(&mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

struct RegionSession {
    ws: WsSession,
    state: JoinState,
}

impl RegionSession {
    fn connect(region: Region, config: &Config) -> PhotonResult<Self> {
        let ns_url = format!("{NAME_SERVER}/{APP_ID}?libversion={LIB_VERSION}");
        let mut ns = WsSession::connect(&ns_url, config)?;
        let ns_auth = ns.request(
            OP_AUTHENTICATE,
            &[
                json!(PARAM_APP_ID),
                json!(APP_ID),
                json!(PARAM_APP_VERSION),
                json!(config.app_version.as_str()),
                json!(PARAM_REGION),
                json!(region.code()),
            ],
            config.response_timeout,
        )?;
        let master_base = ns_auth
            .val_str(PARAM_ADDRESS)
            .ok_or(ProtocolError::MissingMasterAddress)?
            .to_owned();
        let secret = ns_auth.val_str(PARAM_SECRET).map(str::to_owned);
        ns.close();

        let master_base = master_base.trim().trim_end_matches('/');
        if !master_base.starts_with("wss://") {
            return Err(ProtocolError::NonWssMaster.into());
        }
        let master_url = format!("{master_base}/{APP_ID}?libversion={LIB_VERSION}");
        let mut master = WsSession::connect(&master_url, config)?;
        let auth_vals = match secret {
            Some(secret) => vec![json!(PARAM_SECRET), json!(secret)],
            None => vec![
                json!(PARAM_APP_ID),
                json!(APP_ID),
                json!(PARAM_APP_VERSION),
                json!(config.app_version.as_str()),
            ],
        };
        master.request(OP_AUTHENTICATE, &auth_vals, config.response_timeout)?;
        master.send_op(OP_JOIN_LOBBY, &[])?;

        let mut state = JoinState::new();
        let deadline = Instant::now() + config.response_timeout;
        while !state.ready() {
            let missing = if state.join_acked {
                TimeoutStage::InitialRoomList
            } else {
                TimeoutStage::JoinLobbyResponse
            };
            if Instant::now() >= deadline {
                return Err(PhotonError::Timeout { stage: missing });
            }
            let Some(msg) = master.next_message(deadline)? else {
                return Err(PhotonError::Timeout { stage: missing });
            };
            state.handle(&msg)?;
        }
        Ok(Self { ws: master, state })
    }

    fn rooms(&self) -> Vec<Room> {
        self.state.rooms.snapshot()
    }

    fn close(&mut self) {
        self.ws.close();
    }

    fn poll_update(&mut self, timeout: Duration) -> PhotonResult<Option<Vec<Room>>> {
        let deadline = Instant::now() + timeout;
        loop {
            let Some(msg) = self.ws.next_message(deadline)? else {
                return Ok(None);
            };
            let changed = self.state.handle(&msg)?;
            if changed && self.state.ready() {
                return Ok(Some(self.state.rooms.snapshot()));
            }
        }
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

pub(crate) fn spawn_regions(updates: &watch::Sender<Lobby>, config: &Config) -> PhotonResult<()> {
    for region in Region::ALL {
        let updates = updates.clone();
        let config = config.clone();
        let handle = thread::Builder::new()
            .name(format!("photon-{}", region.code()))
            .spawn(move || {
                run_region(region, &config, |snapshot| {
                    updates.send_if_modified(|lobby| lobby.update(snapshot));
                });
            })
            .map_err(|source| PhotonError::Spawn { region, source })?;
        drop(handle);
    }
    Ok(())
}

fn run_region<F>(region: Region, config: &Config, mut emit: F)
where
    F: FnMut(Snapshot),
{
    let route = config
        .proxy
        .as_ref()
        .map_or_else(|| "direct".to_owned(), |proxy| format!("via {proxy}"));
    let mut backoff = MIN_BACKOFF;
    loop {
        let connected_for = match RegionSession::connect(region, config) {
            Ok(mut session) => {
                let started = Instant::now();
                let rooms = session.rooms();
                info!(
                    region = region.code(),
                    rooms = rooms.len(),
                    route = %route,
                    "Photon region connected"
                );
                emit(Snapshot {
                    region,
                    rooms: Some(rooms),
                });
                loop {
                    match session.poll_update(POLL_INTERVAL) {
                        Ok(Some(rooms)) => {
                            debug!(
                                region = region.code(),
                                rooms = rooms.len(),
                                "Photon room list updated"
                            );
                            emit(Snapshot {
                                region,
                                rooms: Some(rooms),
                            });
                        }
                        Ok(None) => {}
                        Err(error) => {
                            emit(Snapshot {
                                region,
                                rooms: None,
                            });
                            warn!(
                                region = region.code(),
                                error = %error,
                                route = %route,
                                "Photon region disconnected"
                            );
                            break;
                        }
                    }
                }
                let connected_for = started.elapsed();
                session.close();
                Some(connected_for)
            }
            Err(error) => {
                emit(Snapshot {
                    region,
                    rooms: None,
                });
                warn!(
                    region = region.code(),
                    error = %error,
                    route = %route,
                    "Photon connection failed; reconnecting"
                );
                None
            }
        };
        let delay = retry_delay(backoff, connected_for);
        info!(
            region = region.code(),
            delay_secs = delay.as_secs(),
            "waiting to reconnect Photon region"
        );
        thread::sleep(delay);
        backoff = next_backoff(delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        error::{ConfigError, PhotonError},
        lobby::Lobby,
    };

    fn parse_msg(value: &Value) -> PhotonMessage {
        PhotonMessage::parse(&value.to_string()).unwrap()
    }

    fn join_ok() -> PhotonMessage {
        PhotonMessage::parse(r#"{"err":0,"res":229,"msg":null}"#).unwrap()
    }

    fn room_event(evt: i64, rooms: &Value) -> PhotonMessage {
        parse_msg(&json!({ "evt": evt, "vals": [PARAM_GAME_LIST, rooms] }))
    }

    #[test]
    fn frames_round_trip_with_utf16_lengths_and_batch() {
        let first = "~j~{\"room\":\"é😀\"}";
        let second = "~m~36~m~uuid";
        let text = format!("{}{}", encode_frame(first), encode_frame(second));
        assert_eq!(
            decode_frames(&text).unwrap(),
            vec![first.to_owned(), second.to_owned()]
        );
        assert!(decode_frames("not-a-frame").is_err());
        assert!(decode_frames("~m~999~m~short").is_err());
        assert!(decode_frames("~m~0~m~x").is_err());
        assert!(decode_frames("~m~1~m~😀").is_err());
        assert!(decode_frames("~m~x~m~x").is_err());
        assert!(decode_frames("~m~1~m").is_err());
    }

    #[test]
    fn parses_room_fields_and_never_publishes_steam_server_id() {
        let fixture = json!({
            "evt": 230,
            "vals": [222, {
                "Fresh Start": {
                    "CurrentPlayersPlusBots": 1,
                    "253": true,
                    "252": 1,
                    "SteamServerID": 93_635_678,
                    "Ship_Type": "E_INTREPID",
                    "Private": false,
                    "255": 5,
                    "GenSettings": "opaque",
                    "PlayerSteamIDs": "76561198053901406,"
                },
                "Test": {
                    "CurrentPlayersPlusBots": 3,
                    "252": 2,
                    "255": 5,
                    "Ship_Type": "E_ROLAND",
                    "Private": true,
                    "SteamServerID": null
                },
                "Minimal": {
                    "252": 1,
                    "Private": "true"
                }
            }]
        });
        let mut state = JoinState::new();
        state.handle(&join_ok()).unwrap();
        assert!(state.handle(&parse_msg(&fixture)).unwrap());
        assert!(state.ready());
        let rooms = state.rooms.snapshot();
        assert_eq!(
            rooms,
            vec![
                Room {
                    name: "Fresh Start".into(),
                    humans: Some(1),
                    max: Some(5),
                    occupancy: Some(1),
                    ship: Some("E_INTREPID".into()),
                    private: Some(false),
                    steam: true,
                },
                Room {
                    name: "Minimal".into(),
                    humans: Some(1),
                    max: None,
                    occupancy: None,
                    ship: None,
                    private: None,
                    steam: false,
                },
                Room {
                    name: "Test".into(),
                    humans: Some(2),
                    max: Some(5),
                    occupancy: Some(3),
                    ship: Some("E_ROLAND".into()),
                    private: Some(true),
                    steam: true,
                },
            ]
        );

        let mut lobby = Lobby::default();
        lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(rooms),
        });
        let payload = lobby.render("v1.2.10_1.104").to_string();
        assert!(payload.contains("Fresh Start"));
        assert!(!payload.contains("SteamServerID"));
        assert!(!payload.contains("93_635_678"));
        assert!(!payload.contains("76561198053901406"));
    }

    #[test]
    fn empty_list_is_not_ready_without_join_response() {
        let mut state = JoinState::new();
        assert!(!state.ready());
        assert!(
            state
                .handle(&room_event(EVENT_GAME_LIST, &json!({})))
                .unwrap()
        );
        assert!(!state.ready());
        assert!(!state.handle(&join_ok()).unwrap());
        assert!(state.ready());
        assert_eq!(state.rooms.snapshot().len(), 0);

        let mut reverse = JoinState::new();
        assert!(!reverse.handle(&join_ok()).unwrap());
        assert!(!reverse.ready());
        reverse
            .handle(&room_event(EVENT_GAME_LIST, &json!({})))
            .unwrap();
        assert!(reverse.ready());
        assert_eq!(reverse.rooms.snapshot().len(), 0);
    }

    #[test]
    fn updates_merge_properties_and_remove_rooms() {
        let mut state = JoinState::new();
        state.handle(&join_ok()).unwrap();
        state
            .handle(&room_event(
                EVENT_GAME_LIST,
                &json!({
                    "Alpha": {
                        "252": 1,
                        "255": 5,
                        "Ship_Type": "E_INTREPID",
                        "CurrentPlayersPlusBots": 2,
                        "Private": false,
                        "SteamServerID": 1
                    },
                    "Beta": { "252": 2, "255": 4 }
                }),
            ))
            .unwrap();
        state
            .handle(&room_event(
                EVENT_GAME_LIST_UPDATE,
                &json!({
                    "Alpha": { "252": 4, "CurrentPlayersPlusBots": 6 },
                    "Beta": { "251": true },
                    "Gamma": { "255": 8, "Ship_Type": "E_ROLAND" }
                }),
            ))
            .unwrap();
        let rooms = state.rooms.snapshot();
        assert_eq!(rooms.len(), 2);
        assert_eq!(rooms[0].name, "Alpha");
        assert_eq!(rooms[0].humans, Some(4));
        assert_eq!(rooms[0].max, Some(5));
        assert_eq!(rooms[0].occupancy, Some(6));
        assert_eq!(rooms[0].ship.as_deref(), Some("E_INTREPID"));
        assert!(rooms[0].steam);
        assert_eq!(rooms[1].name, "Gamma");
        assert_eq!(rooms[1].max, Some(8));
        assert!(!rooms[1].steam);
        assert_eq!(rooms[1].ship.as_deref(), Some("E_ROLAND"));
    }

    #[test]
    fn reports_photon_errors_and_malformed_messages() {
        let mut state = JoinState::new();
        let error = PhotonMessage::parse(
            r#"{"err":-3,"res":229,"msg":"Operation not allowed in current state"}"#,
        )
        .unwrap();
        match state.handle(&error).unwrap_err() {
            PhotonError::OperationFailed { op, code, message } => {
                assert_eq!(op, 229);
                assert_eq!(code, -3);
                assert_eq!(
                    message.as_deref(),
                    Some("Operation not allowed in current state")
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(PhotonMessage::parse(r#"{"evt":230,"vals":[1]}"#).is_err());
        assert!(PhotonMessage::parse("not json").is_err());
        let missing = parse_msg(&json!({ "evt": 230, "vals": [] }));
        assert!(state.handle(&missing).is_err());
    }

    #[test]
    fn reconnect_backoff_doubles_caps_and_resets_after_stable_connection() {
        let mut delay = MIN_BACKOFF;
        assert_eq!(delay, Duration::from_secs(1));
        delay = next_backoff(delay);
        assert_eq!(delay, Duration::from_secs(2));
        for _ in 0..10 {
            delay = next_backoff(delay);
        }
        assert_eq!(delay, MAX_BACKOFF);
        assert_eq!(next_backoff(MAX_BACKOFF), MAX_BACKOFF);
        assert_eq!(retry_delay(MAX_BACKOFF, None), MAX_BACKOFF);
        assert_eq!(retry_delay(MAX_BACKOFF, Some(MIN_BACKOFF)), MAX_BACKOFF);
        assert_eq!(
            retry_delay(MAX_BACKOFF, Some(STABLE_CONNECTION)),
            MIN_BACKOFF
        );
        assert_eq!(
            retry_delay(MAX_BACKOFF, Some(STABLE_CONNECTION + MIN_BACKOFF)),
            MIN_BACKOFF
        );
    }

    #[test]
    fn proxy_config_parses_and_redacts_credentials() {
        assert!(Config::default().proxy.is_none());

        let proxy = ProxyConfig::parse("http://alice:supersecret@127.0.0.1:2080").unwrap();
        assert_eq!(proxy.host, "127.0.0.1");
        assert_eq!(proxy.port, 2080);
        assert_eq!(
            proxy.credentials.as_deref(),
            Some(b"alice:supersecret".as_slice())
        );
        assert_eq!(proxy.to_string(), "http://127.0.0.1:2080");
        assert!(!format!("{proxy:?}").contains("alice"));
        assert!(!format!("{proxy:?}").contains("supersecret"));
        let config = Config::new("v1.2.10_1.104".into(), Some(proxy));
        let debug = format!("{config:?}");
        assert!(!debug.contains("alice"));
        assert!(!debug.contains("supersecret"));

        let default_port = ProxyConfig::parse("http://proxy.local").unwrap();
        assert_eq!(default_port.host, "proxy.local");
        assert_eq!(default_port.port, 80);
        let ipv6 = ProxyConfig::parse("http://[::1]:3128/").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.port, 3128);
        assert_eq!(ipv6.to_string(), "http://[::1]:3128");
        let decoded = ProxyConfig::parse("http://a%40b:p%3Ass@127.0.0.1:8080").unwrap();
        assert_eq!(decoded.credentials.as_deref(), Some(b"a@b:p:ss".as_slice()));

        for raw in [
            "https://127.0.0.1:2080",
            "http://127.0.0.1:0",
            "http://127.0.0.1:bad",
            "http://alice:supersecret@:2080",
            "http://alice:supersecret@127.0.0.1:2080/path",
            "not-a-url",
        ] {
            let error = ProxyConfig::parse(raw).unwrap_err();
            let message = error.to_string();
            assert!(
                !message.contains("alice"),
                "leaked username in error: {message}"
            );
            assert!(
                !message.contains("supersecret"),
                "leaked password in error: {message}"
            );
            let config_error = ConfigError::InvalidProxy { source: error };
            let message = config_error.to_string();
            assert!(
                !message.contains("alice"),
                "leaked username in error: {message}"
            );
            assert!(
                !message.contains("supersecret"),
                "leaked password in error: {message}"
            );
        }
    }

    #[test]
    fn proxy_config_resolution_prefers_cli_and_defaults_direct() {
        assert!(resolve_proxy(None, None).unwrap().is_none());
        assert!(resolve_proxy(None, Some("   ")).unwrap().is_none());
        let from_env = resolve_proxy(None, Some("http://127.0.0.1:2080"))
            .unwrap()
            .unwrap();
        assert_eq!(from_env.to_string(), "http://127.0.0.1:2080");
        let from_cli = resolve_proxy(Some("http://127.0.0.1:3128"), Some("http://127.0.0.1:2080"))
            .unwrap()
            .unwrap();
        assert_eq!(from_cli.port, 3128);
        let source = resolve_proxy(Some("http://alice:supersecret@:9999"), None).unwrap_err();
        let message = source.to_string();
        assert!(!message.contains("alice"));
        assert!(!message.contains("supersecret"));
    }

    #[test]
    fn proxy_connect_negotiation_and_failures() {
        use std::net::TcpListener;

        fn run(
            response: &'static str,
            target_host: &str,
            target_port: u16,
            proxy: &ProxyConfig,
        ) -> (PhotonResult<()>, String) {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 256];
                while !request.ends_with(b"\r\n\r\n") {
                    let n = stream.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                }
                stream.write_all(response.as_bytes()).unwrap();
                String::from_utf8_lossy(&request).into_owned()
            });
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let result = proxy_connect(&mut stream, target_host, target_port, proxy);
            let request = handle.join().unwrap();
            (result, request)
        }

        let auth_proxy = ProxyConfig::parse("http://alice:supersecret@127.0.0.1:2080").unwrap();
        let (ok, request) = run(
            "HTTP/1.1 200 Connection established\r\n\r\n",
            "master.example",
            443,
            &auth_proxy,
        );
        assert!(ok.is_ok());
        assert!(request.starts_with("CONNECT master.example:443 HTTP/1.1\r\n"));
        assert!(request.contains("\r\nHost: master.example:443\r\n"));
        assert!(request.contains("Proxy-Authorization: Basic YWxpY2U6c3VwZXJzZWNyZXQ=\r\n"));

        let plain_proxy = ProxyConfig::parse("http://127.0.0.1:2080").unwrap();
        let (ok, request) = run(
            "HTTP/1.1 200 OK\r\n\r\n",
            "master.example",
            443,
            &plain_proxy,
        );
        assert!(ok.is_ok());
        assert!(!request.contains("Proxy-Authorization"));

        let (err, _) = run(
            "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Agent: test\r\n\r\n",
            "master.example",
            443,
            &auth_proxy,
        );
        let message = err.unwrap_err().to_string();
        assert!(message.contains("407"));
        assert!(!message.contains("alice"));
        assert!(!message.contains("supersecret"));

        let (err, _) = run("not-http\r\n\r\n", "master.example", 443, &auth_proxy);
        let message = err.unwrap_err().to_string();
        assert!(message.contains("invalid proxy CONNECT response"));
        assert!(!message.contains("alice"));
        assert!(!message.contains("supersecret"));
    }

    #[test]
    fn ipv6_hosts_and_targets_are_formatted_without_double_brackets() {
        assert_eq!(host_port("2001:db8::1", 443), "[2001:db8::1]:443");
        assert_eq!(host_port("[2001:db8::1]", 443), "[2001:db8::1]:443");
        assert_eq!(host_port("master.example", 443), "master.example:443");
        assert_eq!(host_without_brackets("[2001:db8::1]"), "2001:db8::1");
        assert_eq!(host_without_brackets("2001:db8::1"), "2001:db8::1");

        let uri: Uri = "wss://[2001:db8::1]:8443/socket".parse().unwrap();
        let host = host_without_brackets(uri.host().unwrap()).to_owned();
        assert_eq!(host, "2001:db8::1");
        assert_eq!(host_port(&host, 8443), "[2001:db8::1]:8443");

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 256];
            while !request.ends_with(b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let proxy = ProxyConfig::parse("http://[2001:db8::2]:3128").unwrap();
        let result = proxy_connect(&mut stream, &host, 8443, &proxy);
        let request = handle.join().unwrap();
        assert!(result.is_ok());
        assert!(request.starts_with("CONNECT [2001:db8::1]:8443 HTTP/1.1\r\n"));
        assert!(request.contains("\r\nHost: [2001:db8::1]:8443\r\n"));
    }
}
