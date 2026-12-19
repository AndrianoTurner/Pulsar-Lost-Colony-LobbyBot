use std::{
    io::ErrorKind,
    num::NonZeroU64,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::error::{DiscordError, DiscordResult};
use reqwest::{Client, StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{fs, time::sleep};
use tracing::{info, warn};

const API: &str = "https://discord.com/api";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "message_id", rename_all = "snake_case")]
enum State {
    New,
    Pending,
    Published(NonZeroU64),
}

struct Webhook {
    id: NonZeroU64,
    token: String,
}

impl Webhook {
    fn parse(raw: &str) -> Option<Self> {
        let path = raw.strip_prefix("https://discord.com/api/")?;
        let path = path.strip_prefix("v10/").unwrap_or(path);
        let path = path.strip_prefix("webhooks/")?;

        let (id, token) = path.split_once('/')?;

        let valid_token = !token.is_empty()
            && token != "."
            && token != ".."
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'));

        if id.is_empty()
            || id.starts_with('0')
            || !id.bytes().all(|b| b.is_ascii_digit())
            || !valid_token
        {
            return None;
        }

        Some(Self {
            id: id.parse().ok()?,
            token: token.to_owned(),
        })
    }

    fn url(&self, api_base: &str, suffix: &str) -> String {
        format!("{api_base}/webhooks/{}/{}{suffix}", self.id, self.token)
    }
}

pub struct Discord {
    client: Client,
    webhook: Webhook,
    path: PathBuf,
    state: State,
    api_base: String,
}

impl Discord {
    pub async fn new(webhook: &str, directory: &Path) -> DiscordResult<Self> {
        Self::new_with_base(webhook, directory, API).await
    }

    async fn new_with_base(webhook: &str, directory: &Path, api_base: &str) -> DiscordResult<Self> {
        let webhook = Webhook::parse(webhook).ok_or(DiscordError::InvalidWebhook)?;

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!(
                "DiscordBot (pulsar-lobby-bot, ",
                env!("CARGO_PKG_VERSION"),
                ")"
            ))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| DiscordError::ClientInit)?;

        let path = directory.join(format!("{}.json", webhook.id));

        let state = match fs::read(&path).await {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|source| DiscordError::StateParse {
                    path: path.clone(),
                    source,
                })?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => State::New,
            Err(source) => return Err(DiscordError::StateRead { path, source }),
        };

        Ok(Self {
            client,
            webhook,
            path,
            state,
            api_base: api_base.to_owned(),
        })
    }

    async fn save(&mut self, state: State) -> DiscordResult<()> {
        let temp = self.path.with_extension("tmp");

        let bytes =
            serde_json::to_vec(&state).map_err(|source| DiscordError::StateSerialize { source })?;

        fs::write(&temp, bytes)
            .await
            .map_err(|source| DiscordError::StateIo {
                context: format!(
                    "cannot write Discord message state file {}; check that the service can write to the state directory and that disk space is available",
                    temp.display()
                ),
                source,
            })?;

        fs::File::open(&temp)
            .await
            .map_err(|source| DiscordError::StateIo {
                context: format!(
                    "cannot reopen Discord message state temp file {}",
                    temp.display()
                ),
                source,
            })?
            .sync_all()
            .await
            .map_err(|source| DiscordError::StateIo {
                context: format!(
                    "cannot flush Discord message state temp file {} to disk",
                    temp.display()
                ),
                source,
            })?;

        fs::rename(&temp, &self.path)
            .await
            .map_err(|source| DiscordError::StateIo {
                context: format!(
                    "cannot replace Discord message state file {}; check that the service can write to the state directory",
                    self.path.display()
                ),
                source,
            })?;

        let parent = self
            .path
            .parent()
            .ok_or_else(|| DiscordError::StatePathHasNoParent {
                path: self.path.clone(),
            })?;

        fs::File::open(parent)
            .await
            .map_err(|source| DiscordError::StateIo {
                context: format!(
                    "cannot open Discord state directory {} to flush the state file",
                    parent.display()
                ),
                source,
            })?
            .sync_all()
            .await
            .map_err(|source| DiscordError::StateIo {
                context: format!(
                    "cannot flush Discord state directory {} to disk",
                    parent.display()
                ),
                source,
            })?;

        self.state = state;

        Ok(())
    }

    pub async fn publish(&mut self, payload: Value) -> DiscordResult<()> {
        let mut delay = Duration::from_secs(1);

        loop {
            let done = match self.state {
                State::Pending => {
                    return Err(DiscordError::PendingOutcomeUnknown {
                        path: self.path.clone(),
                    });
                }
                State::New => self.publish_new(&payload, &mut delay).await?,
                State::Published(id) => self.edit_published(id, &payload, &mut delay).await?,
            };

            if done {
                return Ok(());
            }
        }
    }

    async fn publish_new(&mut self, payload: &Value, delay: &mut Duration) -> DiscordResult<bool> {
        // Persist before sending so an ambiguous POST never creates a duplicate.
        self.save(State::Pending).await?;
        let result = self
            .client
            .post(self.webhook.url(&self.api_base, "?wait=true"))
            .json(payload)
            .send()
            .await;

        let response = match result {
            Ok(response) => response,
            Err(error) if error.is_connect() => {
                self.save(State::New).await?;

                warn!(
                    delay_secs = delay.as_secs(),
                    "Discord webhook connection failed; retrying"
                );
                sleep(*delay).await;
                double_delay(delay);

                return Ok(false);
            }
            Err(_) => {
                return Err(DiscordError::PendingOutcomeUnknown {
                    path: self.path.clone(),
                });
            }
        };

        let status = response.status();

        if status.is_success() {
            let Ok(id) = read_json(response).await.and_then(|body| message_id(&body)) else {
                return Err(DiscordError::PendingOutcomeUnknown {
                    path: self.path.clone(),
                });
            };
            self.save(State::Published(id)).await?;
            info!(message_id = id.get(), "created Discord lobby message");
            return Ok(true);
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            let wait = retry_after(response).await;
            self.save(State::New).await?;
            warn!(
                delay_secs = wait.as_secs(),
                "Discord webhook rate limited; retrying"
            );
            sleep(wait).await;
            return Ok(false);
        }

        if status == StatusCode::REQUEST_TIMEOUT {
            // A timed-out POST may have created the message; keep Pending for recovery.
            return Err(DiscordError::PendingOutcomeUnknown {
                path: self.path.clone(),
            });
        }

        if status.is_client_error() {
            let code = error_code(response).await;
            self.save(State::New).await?;

            return Err(match status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    DiscordError::WebhookUnauthorized { status, code }
                }
                StatusCode::NOT_FOUND => DiscordError::WebhookNotFound { code },
                _ => DiscordError::MessageRejected { status, code },
            });
        }

        Err(DiscordError::PendingOutcomeUnknown {
            path: self.path.clone(),
        })
    }

    async fn edit_published(
        &mut self,
        id: NonZeroU64,
        payload: &Value,
        delay: &mut Duration,
    ) -> DiscordResult<bool> {
        let result = self
            .client
            .patch(self.webhook.url(&self.api_base, &format!("/messages/{id}")))
            .json(payload)
            .send()
            .await;

        let Ok(response) = result else {
            warn!(
                delay_secs = delay.as_secs(),
                "Discord webhook edit failed; retrying"
            );
            sleep(*delay).await;
            double_delay(delay);
            return Ok(false);
        };

        let status = response.status();

        if status.is_success() {
            info!(message_id = id.get(), "edited Discord lobby message");
            return Ok(true);
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            let wait = retry_after(response).await;
            warn!(
                delay_secs = wait.as_secs(),
                "Discord webhook rate limited; retrying"
            );
            sleep(wait).await;
            return Ok(false);
        }

        if status == StatusCode::NOT_FOUND {
            let code = error_code(response).await;
            if code == Some(10008) {
                warn!(
                    message_id = id.get(),
                    "Discord message was deleted; creating a replacement"
                );
                self.save(State::New).await?;
                return Ok(false);
            }
            return Err(DiscordError::EditNotFound { code });
        }

        if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
            warn!(
                delay_secs = delay.as_secs(),
                "Discord webhook edit failed; retrying"
            );
            sleep(*delay).await;
            double_delay(delay);
            return Ok(false);
        }

        let code = error_code(response).await;
        Err(DiscordError::EditRejected { status, code })
    }
}

fn double_delay(delay: &mut Duration) {
    *delay = (*delay * 2).min(Duration::from_secs(30));
}

async fn read_json(response: reqwest::Response) -> DiscordResult<Value> {
    let bytes = response
        .bytes()
        .await
        .map_err(|_| DiscordError::ResponseRead)?;

    serde_json::from_slice(&bytes).map_err(|source| DiscordError::InvalidJson { source })
}

fn message_id(body: &Value) -> DiscordResult<NonZeroU64> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or(DiscordError::MissingMessageId)?;

    id.parse()
        .map_err(|source| DiscordError::InvalidMessageId { source })
}

async fn error_code(response: reqwest::Response) -> Option<u64> {
    read_json(response).await.ok()?.get("code")?.as_u64()
}

async fn retry_after(response: reqwest::Response) -> Duration {
    let header = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<f64>().ok());

    let body = read_json(response)
        .await
        .ok()
        .and_then(|body| body.get("retry_after").and_then(Value::as_f64));

    body.or(header)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .unwrap_or(Duration::from_secs(5))
        .max(Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use std::{
        fmt::Write as _,
        fs as std_fs,
        io::{Read as _, Write as _},
        net::{TcpListener, TcpStream},
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        thread::{self, JoinHandle},
    };

    use serde_json::json;

    use super::*;

    const WEBHOOK_ID: &str = "123456789012345678";
    const WEBHOOK_TOKEN: &str = "test-token";
    const WEBHOOK_URL: &str = "https://discord.com/api/webhooks/123456789012345678/test-token";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "pulsar-lobby-bot-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std_fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std_fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct MockResponse {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: &'static str,
    }

    impl MockResponse {
        fn json(status: u16, body: &'static str) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body,
            }
        }

        fn with_header(mut self, name: &'static str, value: &'static str) -> Self {
            self.headers.push((name, value));
            self
        }
    }

    #[derive(Clone, Debug)]
    struct RecordedRequest {
        method: String,
        target: String,
        body: String,
        state_file: Option<String>,
    }

    struct MockServer {
        base_url: String,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockServer {
        fn start(responses: Vec<MockResponse>, probe_path: Option<PathBuf>) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                let mut next_response = responses.into_iter();
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            let Some((method, target, body)) = read_http_request(&mut stream)
                            else {
                                continue;
                            };
                            let state_file = probe_path
                                .as_ref()
                                .and_then(|path| std_fs::read_to_string(path).ok());
                            thread_requests.lock().unwrap().push(RecordedRequest {
                                method,
                                target,
                                body,
                                state_file,
                            });
                            let response = next_response.next().unwrap_or(MockResponse::json(
                                500,
                                r#"{"error":"unexpected request"}"#,
                            ));
                            write_http_response(&mut stream, &response);
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<RecordedRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        let head_end = loop {
            let read = stream.read(&mut buf).ok()?;
            if read == 0 {
                return None;
            }
            data.extend_from_slice(&buf[..read]);
            if let Some(pos) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                break pos + 4;
            }
            if data.len() > 64 * 1024 {
                return None;
            }
        };
        let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
        let content_length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let total = head_end + content_length;
        while data.len() < total {
            let read = stream.read(&mut buf).ok()?;
            if read == 0 {
                return None;
            }
            data.extend_from_slice(&buf[..read]);
        }
        let request_line = head.lines().next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_owned();
        let target = parts.next()?.to_owned();
        let body = String::from_utf8_lossy(&data[head_end..total]).into_owned();
        Some((method, target, body))
    }

    fn write_http_response(stream: &mut TcpStream, response: &MockResponse) {
        let mut head = format!(
            "HTTP/1.1 {} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            response.status,
            response.body.len()
        );
        for (name, value) in &response.headers {
            let _ = write!(head, "{name}: {value}\r\n");
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(response.body.as_bytes());
        let _ = stream.flush();
    }

    fn read_state(path: &Path) -> State {
        let bytes = std_fs::read(path).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn webhook_parse_accepts_valid_urls_and_rejects_invalid() {
        let webhook = Webhook::parse(WEBHOOK_URL).unwrap();
        assert_eq!(webhook.id.get(), 123_456_789_012_345_678);
        assert_eq!(webhook.token, WEBHOOK_TOKEN);

        let versioned =
            Webhook::parse("https://discord.com/api/v10/webhooks/42/abc-DEF_123.~").unwrap();
        assert_eq!(versioned.id.get(), 42);
        assert_eq!(versioned.token, "abc-DEF_123.~");

        for invalid in [
            "http://discord.com/api/webhooks/42/token",
            "https://example.com/api/webhooks/42/token",
            "https://discord.com/api/webhooks/0/token",
            "https://discord.com/api/webhooks/042/token",
            "https://discord.com/api/webhooks/abc/token",
            "https://discord.com/api/webhooks/42/",
            "https://discord.com/api/webhooks//token",
            "https://discord.com/api/webhooks/42/.",
            "https://discord.com/api/webhooks/42/..",
            "https://discord.com/api/webhooks/42/token/extra",
            "https://discord.com/api/webhooks/42/token?query",
            "https://discord.com/api/webhooks/42/bad?token",
        ] {
            assert!(Webhook::parse(invalid).is_none(), "accepted {invalid}");
        }
    }

    #[test]
    fn state_serde_round_trips_and_parses_manual_recovery_json() {
        let published_id = NonZeroU64::new(123_456_789_012_345_678).unwrap();
        for state in [State::New, State::Pending, State::Published(published_id)] {
            let serialized = serde_json::to_string(&state).unwrap();
            let decoded: State = serde_json::from_str(&serialized).unwrap();
            assert_eq!(decoded, state);
        }
        assert_eq!(
            serde_json::to_value(State::New).unwrap(),
            json!({"status": "new"})
        );
        assert_eq!(
            serde_json::to_value(State::Pending).unwrap(),
            json!({"status": "pending"})
        );
        assert_eq!(
            serde_json::to_value(State::Published(published_id)).unwrap(),
            json!({"status": "published", "message_id": 123_456_789_012_345_678_u64})
        );
        let recovery: State =
            serde_json::from_str(r#"{"status":"published","message_id":987654321012345678}"#)
                .unwrap();
        assert_eq!(
            recovery,
            State::Published(NonZeroU64::new(987_654_321_012_345_678).unwrap())
        );
        assert!(serde_json::from_str::<State>(r#"{"status":"published"}"#).is_err());
        assert!(serde_json::from_str::<State>(r#"{"status":"unknown"}"#).is_err());
    }

    #[test]
    fn message_id_validates_present_and_parses_string_ids() {
        assert_eq!(
            message_id(&json!({"id": "123456789012345678"}))
                .unwrap()
                .get(),
            123_456_789_012_345_678
        );
        assert!(matches!(
            message_id(&json!({"id": "0"})),
            Err(DiscordError::InvalidMessageId { .. })
        ));
        assert!(matches!(
            message_id(&json!({"id": "not-a-number"})),
            Err(DiscordError::InvalidMessageId { .. })
        ));
        assert!(matches!(
            message_id(&json!({})),
            Err(DiscordError::MissingMessageId)
        ));
        assert!(matches!(
            message_id(&json!({"id": 123})),
            Err(DiscordError::MissingMessageId)
        ));
    }

    #[tokio::test]
    async fn retry_after_prefers_body_then_header_then_fallback() {
        let server = MockServer::start(
            vec![
                MockResponse::json(429, r#"{"retry_after":3.5}"#).with_header("Retry-After", "9"),
                MockResponse::json(429, r#"{"retry_after":"invalid"}"#)
                    .with_header("Retry-After", "4.5"),
                MockResponse::json(429, r"{}"),
                MockResponse::json(429, r#"{"retry_after":0.25}"#),
                MockResponse::json(429, r#"{"retry_after":"invalid"}"#)
                    .with_header("Retry-After", "nonsense"),
            ],
            None,
        );
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for expected in [
            Duration::from_secs_f64(3.5),
            Duration::from_secs_f64(4.5),
            Duration::from_secs(5),
            Duration::from_secs(1),
            Duration::from_secs(5),
        ] {
            let response = client.get(server.base_url.as_str()).send().await.unwrap();
            assert_eq!(retry_after(response).await, expected);
        }
    }

    #[tokio::test]
    async fn publish_new_saves_pending_before_post_and_published_after_success() {
        let directory = TempDir::new("publish-new");
        let state_path = directory.path().join(format!("{WEBHOOK_ID}.json"));
        let server = MockServer::start(
            vec![MockResponse::json(200, r#"{"id":"987654321012345678"}"#)],
            Some(state_path.clone()),
        );
        let mut discord = Discord::new_with_base(WEBHOOK_URL, directory.path(), &server.base_url)
            .await
            .unwrap();
        discord.publish(json!({"content": "hello"})).await.unwrap();

        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].target,
            format!("/webhooks/{WEBHOOK_ID}/{WEBHOOK_TOKEN}?wait=true")
        );
        assert!(requests[0].body.contains("hello"));
        assert_eq!(
            serde_json::from_str::<State>(requests[0].state_file.as_deref().unwrap()).unwrap(),
            State::Pending
        );
        assert_eq!(
            read_state(&state_path),
            State::Published(NonZeroU64::new(987_654_321_012_345_678).unwrap())
        );
    }

    #[tokio::test]
    async fn edit_not_found_without_unknown_message_keeps_published_state() {
        for (body, expected_code) in [(r#"{"code":10015}"#, Some(10015)), (r"{}", None)] {
            let directory = TempDir::new("edit-not-found");
            let state_path = directory.path().join(format!("{WEBHOOK_ID}.json"));
            std_fs::write(&state_path, r#"{"status":"published","message_id":111}"#).unwrap();
            let server = MockServer::start(
                vec![MockResponse::json(404, body)],
                Some(state_path.clone()),
            );
            let mut discord =
                Discord::new_with_base(WEBHOOK_URL, directory.path(), &server.base_url)
                    .await
                    .unwrap();
            let error = discord
                .publish(json!({"content": "hello"}))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                DiscordError::EditNotFound { code } if code == expected_code
            ));
            let requests = server.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].method, "PATCH");
            assert_eq!(
                requests[0].target,
                format!("/webhooks/{WEBHOOK_ID}/{WEBHOOK_TOKEN}/messages/111")
            );
            assert_eq!(
                read_state(&state_path),
                State::Published(NonZeroU64::new(111).unwrap())
            );
        }
    }

    #[tokio::test]
    async fn edit_404_unknown_message_saves_new_then_creates_replacement() {
        let directory = TempDir::new("edit-unknown-message");
        let state_path = directory.path().join(format!("{WEBHOOK_ID}.json"));
        std_fs::write(&state_path, r#"{"status":"published","message_id":111}"#).unwrap();
        let server = MockServer::start(
            vec![
                MockResponse::json(404, r#"{"code":10008,"message":"Unknown Message"}"#),
                MockResponse::json(200, r#"{"id":"222222222222222222"}"#),
            ],
            Some(state_path.clone()),
        );
        let mut discord = Discord::new_with_base(WEBHOOK_URL, directory.path(), &server.base_url)
            .await
            .unwrap();
        let payload = json!({"content": "hello"});
        let mut delay = Duration::from_secs(1);
        let edited = discord
            .edit_published(NonZeroU64::new(111).unwrap(), &payload, &mut delay)
            .await
            .unwrap();
        assert!(!edited);
        assert_eq!(read_state(&state_path), State::New);
        let first = server.requests();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].method, "PATCH");
        assert_eq!(
            first[0].target,
            format!("/webhooks/{WEBHOOK_ID}/{WEBHOOK_TOKEN}/messages/111")
        );
        assert_eq!(
            serde_json::from_str::<State>(first[0].state_file.as_deref().unwrap()).unwrap(),
            State::Published(NonZeroU64::new(111).unwrap())
        );

        discord.publish(payload).await.unwrap();
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].method, "POST");
        assert_eq!(
            requests[1].target,
            format!("/webhooks/{WEBHOOK_ID}/{WEBHOOK_TOKEN}?wait=true")
        );
        assert_eq!(
            serde_json::from_str::<State>(requests[1].state_file.as_deref().unwrap()).unwrap(),
            State::Pending
        );
        assert_eq!(
            read_state(&state_path),
            State::Published(NonZeroU64::new(222_222_222_222_222_222).unwrap())
        );
    }
}
