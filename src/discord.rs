use std::{fmt, num::NonZeroU64, time::Duration};

use crate::{
    error::{DiscordAction, DiscordError, DiscordResult},
    lobby::{FOOTER_PREFIX, Region},
};
use reqwest::{
    Client, Method, StatusCode,
    header::{AUTHORIZATION, HeaderValue, RETRY_AFTER},
};
use serde_json::Value;
use tokio::{task::JoinSet, time::sleep};
use tracing::{info, warn};

const API: &str = "https://discord.com/api";
const USER_AGENT: &str = concat!(
    "DiscordBot (https://github.com/AndrianoTurner/Pulsar-Lost-Colony-LobbyBot, ",
    env!("CARGO_PKG_VERSION"),
    ")"
);
const MAX_ATTEMPTS: u8 = 5;
const MAX_DELETE_RECOVERIES: u8 = 5;
const RETRY_START: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);
const MIN_RETRY_AFTER: Duration = Duration::from_millis(100);

pub struct Discord {
    api: Api,
    bot_user_id: Option<NonZeroU64>,
    channels: Vec<ChannelPublisher>,
}

impl fmt::Debug for Discord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Discord")
            .field(
                "channel_ids",
                &self
                    .channels
                    .iter()
                    .map(|channel| channel.channel_id)
                    .collect::<Vec<_>>(),
            )
            .field("bot_user_id", &self.bot_user_id)
            .field(
                "message_ids",
                &self
                    .channels
                    .iter()
                    .map(|channel| channel.message_id)
                    .collect::<Vec<_>>(),
            )
            .field("auth", &"<redacted>")
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct Api {
    client: Client,
    auth: HeaderValue,
    base: String,
    retry_start: Duration,
}

#[derive(Clone)]
struct ChannelPublisher {
    channel_id: NonZeroU64,
    message_id: Option<NonZeroU64>,
    needs_pin: bool,
    must_reconcile: bool,
}

enum EditOutcome {
    Edited,
    Deleted,
}

enum PinOutcome {
    Pinned,
    Deleted,
}

enum PinAttempt {
    Pinned,
    Retained,
    Deleted,
}

enum CreateOutcome {
    Created(NonZeroU64),
    RateLimited { wait: Duration },
    Ambiguous,
}

impl Discord {
    pub fn new(token: &str, channel_ids: &[NonZeroU64]) -> DiscordResult<Self> {
        Self::new_with_base(token, channel_ids, API)
    }

    fn new_with_base(token: &str, channel_ids: &[NonZeroU64], base: &str) -> DiscordResult<Self> {
        if channel_ids.is_empty() {
            return Err(DiscordError::NoChannels);
        }

        let auth = HeaderValue::from_str(&format!("Bot {token}"))
            .map_err(|_| DiscordError::InvalidToken)?;

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| DiscordError::ClientInit)?;

        let channels = channel_ids
            .iter()
            .copied()
            .map(ChannelPublisher::new)
            .collect();

        Ok(Self {
            api: Api {
                client,
                auth,
                base: base.to_owned(),
                retry_start: RETRY_START,
            },
            bot_user_id: None,
            channels,
        })
    }

    pub async fn publish(&mut self, payload: &Value) -> DiscordResult<bool> {
        let bot_id = self.resolve_bot_user_id().await?;
        let mut tasks = JoinSet::new();

        for (index, channel) in self.channels.iter().enumerate() {
            let api = self.api.clone();
            let payload = payload.clone();
            let mut channel = channel.clone();
            tasks.spawn(async move {
                let result = channel.publish(&api, bot_id, &payload).await;
                (index, channel, result)
            });
        }

        let mut published = false;
        let mut unauthorized = None;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, channel, result)) => {
                    match result {
                        Ok(()) => published = true,
                        Err(error) => {
                            warn!(
                                channel_id = channel.channel_id.get(),
                                %error,
                                "Discord channel update failed; will retry on a later cycle"
                            );
                            if matches!(&error, DiscordError::Unauthorized { .. })
                                && unauthorized.is_none()
                            {
                                unauthorized = Some(error);
                            }
                        }
                    }
                    self.channels[index] = channel;
                }
                Err(error) => {
                    warn!(%error, "Discord channel task failed");
                }
            }
        }

        if let Some(error) = unauthorized {
            return Err(error);
        }
        Ok(published)
    }

    async fn resolve_bot_user_id(&mut self) -> DiscordResult<NonZeroU64> {
        if let Some(id) = self.bot_user_id {
            return Ok(id);
        }
        let url = format!("{}/users/@me", self.api.base);
        let value = self.api.fetch_json(&url, DiscordAction::ResolveBot).await?;
        let id = bot_user_id(&value)?;
        self.bot_user_id = Some(id);
        Ok(id)
    }
}

impl ChannelPublisher {
    fn new(channel_id: NonZeroU64) -> Self {
        Self {
            channel_id,
            message_id: None,
            needs_pin: false,
            must_reconcile: true,
        }
    }

    async fn publish(
        &mut self,
        api: &Api,
        bot_id: NonZeroU64,
        payload: &Value,
    ) -> DiscordResult<()> {
        let mut delay = api.retry_start;
        let mut create_failures: u8 = 0;
        let mut delete_recoveries: u8 = 0;

        loop {
            if self.must_reconcile {
                self.reconcile(api, bot_id).await?;
                self.must_reconcile = false;
            }

            if let Some(id) = self.message_id {
                if self.needs_pin {
                    match self.try_pin(api, id).await? {
                        PinAttempt::Pinned => self.needs_pin = false,
                        PinAttempt::Retained => {}
                        PinAttempt::Deleted => {
                            self.note_delete_recovery(
                                &mut delete_recoveries,
                                DiscordAction::PinMessage,
                            )?;
                            continue;
                        }
                    }
                }
                match api.edit_message(self.channel_id, id, payload).await? {
                    EditOutcome::Edited => return Ok(()),
                    EditOutcome::Deleted => {
                        self.note_delete_recovery(
                            &mut delete_recoveries,
                            DiscordAction::EditMessage,
                        )?;
                        continue;
                    }
                }
            }

            match api.post_message(self.channel_id, payload).await? {
                CreateOutcome::Created(id) => {
                    self.message_id = Some(id);
                    self.needs_pin = true;
                    match self.try_pin(api, id).await? {
                        PinAttempt::Pinned => self.needs_pin = false,
                        PinAttempt::Retained => {}
                        PinAttempt::Deleted => {
                            self.note_delete_recovery(
                                &mut delete_recoveries,
                                DiscordAction::PinMessage,
                            )?;
                            continue;
                        }
                    }
                    info!(
                        channel_id = self.channel_id.get(),
                        message_id = id.get(),
                        "created Discord lobby message"
                    );
                    return Ok(());
                }
                CreateOutcome::RateLimited { wait } => {
                    create_failures += 1;
                    if create_failures >= MAX_ATTEMPTS {
                        return Err(DiscordError::RetryExhausted {
                            action: DiscordAction::CreateMessage,
                        });
                    }
                    warn!(
                        channel_id = self.channel_id.get(),
                        delay_secs = wait.as_secs(),
                        "Discord message creation rate limited; retrying"
                    );
                    sleep(wait).await;
                }
                CreateOutcome::Ambiguous => {
                    create_failures += 1;
                    self.must_reconcile = true;
                    if create_failures >= MAX_ATTEMPTS {
                        return Err(DiscordError::RetryExhausted {
                            action: DiscordAction::CreateMessage,
                        });
                    }
                    warn!(
                        channel_id = self.channel_id.get(),
                        delay_secs = delay.as_secs(),
                        "Discord message creation outcome is ambiguous; reconciling before retrying"
                    );
                    sleep(delay).await;
                    double_delay(&mut delay);
                }
            }
        }
    }

    async fn try_pin(&self, api: &Api, id: NonZeroU64) -> DiscordResult<PinAttempt> {
        match api.pin_message(self.channel_id, id).await {
            Ok(PinOutcome::Pinned) => Ok(PinAttempt::Pinned),
            Ok(PinOutcome::Deleted) => Ok(PinAttempt::Deleted),
            Err(error) => {
                if matches!(&error, DiscordError::Unauthorized { .. }) {
                    warn!(
                        channel_id = self.channel_id.get(),
                        message_id = id.get(),
                        %error,
                        "Discord message pin failed with a fatal authorization error"
                    );
                    return Err(error);
                }
                warn!(
                    channel_id = self.channel_id.get(),
                    message_id = id.get(),
                    %error,
                    "Discord message pin failed; retaining pending pin for a later cycle"
                );
                Ok(PinAttempt::Retained)
            }
        }
    }

    fn note_delete_recovery(
        &mut self,
        delete_recoveries: &mut u8,
        action: DiscordAction,
    ) -> DiscordResult<()> {
        self.message_id = None;
        self.needs_pin = false;
        self.must_reconcile = true;
        *delete_recoveries += 1;
        if *delete_recoveries >= MAX_DELETE_RECOVERIES {
            return Err(DiscordError::RetryExhausted { action });
        }
        Ok(())
    }

    async fn reconcile(&mut self, api: &Api, bot_id: NonZeroU64) -> DiscordResult<()> {
        let pins_url = api.channel_url(self.channel_id, "/pins");
        let pins = api.fetch_json(&pins_url, DiscordAction::ReadPins).await?;
        if let Some(id) = find_status_message(&pins, bot_id, DiscordAction::ReadPins)? {
            self.message_id = Some(id);
            self.needs_pin = false;
            info!(
                channel_id = self.channel_id.get(),
                message_id = id.get(),
                "adopted pinned Discord lobby message"
            );
            return Ok(());
        }

        // shortcut: only the newest 100 messages are searched when pins are missing; pagination is needed if status messages can be buried deeper.
        let history_url = api.channel_url(self.channel_id, "/messages?limit=100");
        let recent = api
            .fetch_json(&history_url, DiscordAction::ReadHistory)
            .await?;
        if let Some(id) = find_status_message(&recent, bot_id, DiscordAction::ReadHistory)? {
            self.message_id = Some(id);
            self.needs_pin = true;
            info!(
                channel_id = self.channel_id.get(),
                message_id = id.get(),
                "adopted recent Discord lobby message"
            );
            return Ok(());
        }

        self.message_id = None;
        self.needs_pin = false;
        Ok(())
    }
}

impl Api {
    fn request(&self, method: Method, url: String) -> reqwest::RequestBuilder {
        self.client
            .request(method, url)
            .header(AUTHORIZATION, self.auth.clone())
    }

    fn channel_url(&self, channel_id: NonZeroU64, suffix: &str) -> String {
        format!("{}/channels/{channel_id}{suffix}", self.base)
    }

    async fn fetch_json(&self, url: &str, action: DiscordAction) -> DiscordResult<Value> {
        let mut delay = self.retry_start;
        let mut failures: u8 = 0;

        loop {
            let response = match self.request(Method::GET, url.to_owned()).send().await {
                Ok(response) => response,
                Err(error) => {
                    record_failure(&mut failures, action)?;
                    warn!(
                        %error,
                        delay_secs = delay.as_secs(),
                        "Discord request failed; retrying"
                    );
                    sleep(delay).await;
                    double_delay(&mut delay);
                    continue;
                }
            };

            let status = response.status();
            if status.is_success() {
                return read_json(response).await;
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = retry_after(response).await;
                record_failure(&mut failures, action)?;
                warn!(
                    delay_secs = wait.as_secs(),
                    "Discord request rate limited; retrying"
                );
                sleep(wait).await;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                let code = error_code(response).await;
                return Err(DiscordError::Unauthorized { status, code });
            }
            if status == StatusCode::FORBIDDEN {
                let code = error_code(response).await;
                return Err(DiscordError::PermissionDenied {
                    action,
                    status,
                    code,
                });
            }
            if status == StatusCode::NOT_FOUND {
                let code = error_code(response).await;
                if code == Some(10003) {
                    return Err(DiscordError::ChannelNotFound { code });
                }
                return Err(DiscordError::RecoveryRejected {
                    action,
                    status,
                    code,
                });
            }
            if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
                record_failure(&mut failures, action)?;
                warn!(
                    delay_secs = delay.as_secs(),
                    "Discord request failed; retrying"
                );
                sleep(delay).await;
                double_delay(&mut delay);
                continue;
            }

            let code = error_code(response).await;
            return Err(DiscordError::RecoveryRejected {
                action,
                status,
                code,
            });
        }
    }

    async fn edit_message(
        &self,
        channel_id: NonZeroU64,
        message_id: NonZeroU64,
        payload: &Value,
    ) -> DiscordResult<EditOutcome> {
        let url = self.channel_url(channel_id, &format!("/messages/{message_id}"));
        let mut delay = self.retry_start;
        let mut failures: u8 = 0;

        loop {
            let response = match self
                .request(Method::PATCH, url.clone())
                .json(payload)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    record_failure(&mut failures, DiscordAction::EditMessage)?;
                    warn!(
                        channel_id = channel_id.get(),
                        message_id = message_id.get(),
                        %error,
                        delay_secs = delay.as_secs(),
                        "Discord message edit failed; retrying"
                    );
                    sleep(delay).await;
                    double_delay(&mut delay);
                    continue;
                }
            };

            let status = response.status();
            if status.is_success() {
                info!(
                    channel_id = channel_id.get(),
                    message_id = message_id.get(),
                    "edited Discord lobby message"
                );
                return Ok(EditOutcome::Edited);
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = retry_after(response).await;
                record_failure(&mut failures, DiscordAction::EditMessage)?;
                warn!(
                    channel_id = channel_id.get(),
                    message_id = message_id.get(),
                    delay_secs = wait.as_secs(),
                    "Discord message edit rate limited; retrying"
                );
                sleep(wait).await;
                continue;
            }
            if status == StatusCode::NOT_FOUND {
                let code = error_code(response).await;
                if code == Some(10008) {
                    warn!(
                        channel_id = channel_id.get(),
                        message_id = message_id.get(),
                        "Discord message was deleted; reconciling before creating a replacement"
                    );
                    return Ok(EditOutcome::Deleted);
                }
                if code == Some(10003) {
                    return Err(DiscordError::ChannelNotFound { code });
                }
                return Err(DiscordError::EditNotFound { code });
            }
            if status == StatusCode::UNAUTHORIZED {
                let code = error_code(response).await;
                return Err(DiscordError::Unauthorized { status, code });
            }
            if status == StatusCode::FORBIDDEN {
                let code = error_code(response).await;
                return Err(DiscordError::PermissionDenied {
                    action: DiscordAction::EditMessage,
                    status,
                    code,
                });
            }
            if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
                record_failure(&mut failures, DiscordAction::EditMessage)?;
                warn!(
                    channel_id = channel_id.get(),
                    message_id = message_id.get(),
                    delay_secs = delay.as_secs(),
                    "Discord message edit failed; retrying"
                );
                sleep(delay).await;
                double_delay(&mut delay);
                continue;
            }

            let code = error_code(response).await;
            return Err(DiscordError::EditRejected { status, code });
        }
    }

    async fn post_message(
        &self,
        channel_id: NonZeroU64,
        payload: &Value,
    ) -> DiscordResult<CreateOutcome> {
        let url = self.channel_url(channel_id, "/messages");
        let response = match self.request(Method::POST, url).json(payload).send().await {
            Ok(response) => response,
            Err(error) => {
                warn!(
                    channel_id = channel_id.get(),
                    %error,
                    "Discord message creation request failed; reconciling before retrying"
                );
                return Ok(CreateOutcome::Ambiguous);
            }
        };

        let status = response.status();
        if status.is_success() {
            return match read_json(response).await.and_then(|body| message_id(&body)) {
                Ok(id) => Ok(CreateOutcome::Created(id)),
                Err(_) => Ok(CreateOutcome::Ambiguous),
            };
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            let wait = retry_after(response).await;
            return Ok(CreateOutcome::RateLimited { wait });
        }
        if status == StatusCode::UNAUTHORIZED {
            let code = error_code(response).await;
            return Err(DiscordError::Unauthorized { status, code });
        }
        if status == StatusCode::FORBIDDEN {
            let code = error_code(response).await;
            return Err(DiscordError::PermissionDenied {
                action: DiscordAction::CreateMessage,
                status,
                code,
            });
        }
        if status == StatusCode::NOT_FOUND {
            let code = error_code(response).await;
            if code == Some(10003) {
                return Err(DiscordError::ChannelNotFound { code });
            }
            return Err(DiscordError::MessageRejected { status, code });
        }
        if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
            return Ok(CreateOutcome::Ambiguous);
        }

        let code = error_code(response).await;
        Err(DiscordError::MessageRejected { status, code })
    }

    async fn pin_message(
        &self,
        channel_id: NonZeroU64,
        message_id: NonZeroU64,
    ) -> DiscordResult<PinOutcome> {
        let url = self.channel_url(channel_id, &format!("/pins/{message_id}"));
        let mut delay = self.retry_start;
        let mut failures: u8 = 0;

        loop {
            let response = match self.request(Method::PUT, url.clone()).send().await {
                Ok(response) => response,
                Err(error) => {
                    record_failure(&mut failures, DiscordAction::PinMessage)?;
                    warn!(
                        channel_id = channel_id.get(),
                        message_id = message_id.get(),
                        %error,
                        delay_secs = delay.as_secs(),
                        "Discord message pin failed; retrying"
                    );
                    sleep(delay).await;
                    double_delay(&mut delay);
                    continue;
                }
            };

            let status = response.status();
            if status.is_success() {
                info!(
                    channel_id = channel_id.get(),
                    message_id = message_id.get(),
                    "pinned Discord lobby message"
                );
                return Ok(PinOutcome::Pinned);
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = retry_after(response).await;
                record_failure(&mut failures, DiscordAction::PinMessage)?;
                warn!(
                    channel_id = channel_id.get(),
                    message_id = message_id.get(),
                    delay_secs = wait.as_secs(),
                    "Discord message pin rate limited; retrying"
                );
                sleep(wait).await;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                let code = error_code(response).await;
                return Err(DiscordError::Unauthorized { status, code });
            }
            if status == StatusCode::FORBIDDEN {
                let code = error_code(response).await;
                return Err(DiscordError::PermissionDenied {
                    action: DiscordAction::PinMessage,
                    status,
                    code,
                });
            }
            if status == StatusCode::NOT_FOUND {
                let code = error_code(response).await;
                if code == Some(10008) {
                    warn!(
                        channel_id = channel_id.get(),
                        message_id = message_id.get(),
                        "Discord message pin target was deleted; reconciling before creating a replacement"
                    );
                    return Ok(PinOutcome::Deleted);
                }
                if code == Some(10003) {
                    return Err(DiscordError::ChannelNotFound { code });
                }
                return Err(DiscordError::PinRejected { status, code });
            }
            if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
                record_failure(&mut failures, DiscordAction::PinMessage)?;
                warn!(
                    channel_id = channel_id.get(),
                    message_id = message_id.get(),
                    delay_secs = delay.as_secs(),
                    "Discord message pin failed; retrying"
                );
                sleep(delay).await;
                double_delay(&mut delay);
                continue;
            }

            let code = error_code(response).await;
            return Err(DiscordError::PinRejected { status, code });
        }
    }
}

fn record_failure(failures: &mut u8, action: DiscordAction) -> DiscordResult<()> {
    *failures += 1;
    if *failures >= MAX_ATTEMPTS {
        return Err(DiscordError::RetryExhausted { action });
    }
    Ok(())
}

fn double_delay(delay: &mut Duration) {
    *delay = (*delay * 2).min(RETRY_MAX);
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

fn bot_user_id(body: &Value) -> DiscordResult<NonZeroU64> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or(DiscordError::MissingBotUserId)?;

    id.parse()
        .map_err(|source| DiscordError::InvalidBotUserId { source })
}

fn find_status_message(
    body: &Value,
    bot_id: NonZeroU64,
    action: DiscordAction,
) -> DiscordResult<Option<NonZeroU64>> {
    let messages = body.as_array().ok_or(DiscordError::UnexpectedResponse {
        action,
        expected: "an array of messages",
    })?;

    for message in messages {
        if is_status_message(message, bot_id) {
            return message_id(message).map(Some);
        }
    }

    Ok(None)
}

fn is_status_message(message: &Value, bot_id: NonZeroU64) -> bool {
    let Some(author_id) = message
        .get("author")
        .and_then(|author| author.get("id"))
        .and_then(Value::as_str)
        .and_then(|id| id.parse::<NonZeroU64>().ok())
    else {
        return false;
    };

    author_id == bot_id && has_status_marker(message)
}

fn has_status_marker(message: &Value) -> bool {
    let Some(embeds) = message.get("embeds").and_then(Value::as_array) else {
        return false;
    };
    if embeds.len() != Region::ALL.len() {
        return false;
    }

    let titles = embeds
        .iter()
        .zip(Region::ALL)
        .all(|(embed, region)| embed.get("title").and_then(Value::as_str) == Some(region.title()));
    let footer = embeds.iter().all(|embed| {
        embed
            .pointer("/footer/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.starts_with(FOOTER_PREFIX))
    });

    titles || footer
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
        .clamp(MIN_RETRY_AFTER, RETRY_MAX)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        fmt::Write as _,
        io::{ErrorKind, Read as _, Write as _},
        net::{TcpListener, TcpStream},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
    };

    use serde_json::json;

    use super::*;
    use crate::lobby::Lobby;

    const TOKEN: &str = "test-bot-token";
    const BOT_ID: &str = "999999999999999999";
    const CHANNEL_A: &str = "123456789012345678";
    const CHANNEL_B: &str = "222222222222222222";
    const MESSAGE_A: &str = "333333333333333333";
    const MESSAGE_B: &str = "444444444444444444";

    #[derive(Clone)]
    struct MockResponse {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: String,
    }

    impl MockResponse {
        fn json(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
            }
        }

        fn empty(status: u16) -> Self {
            Self::json(status, "")
        }

        fn with_header(mut self, name: &'static str, value: &'static str) -> Self {
            self.headers.push((name, value));
            self
        }
    }

    struct MockRoute {
        method: &'static str,
        target: String,
        responses: VecDeque<MockResponse>,
    }

    fn route(
        method: &'static str,
        target: impl Into<String>,
        responses: Vec<MockResponse>,
    ) -> MockRoute {
        MockRoute {
            method,
            target: target.into(),
            responses: responses.into(),
        }
    }

    #[derive(Clone, Debug)]
    struct RecordedRequest {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.as_str() == name)
                .map(|(_, value)| value.as_str())
        }
    }

    struct MockServer {
        base_url: String,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockServer {
        fn start(routes: Vec<MockRoute>) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                let mut routes = routes;
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            let Some((method, target, headers, body)) =
                                read_http_request(&mut stream)
                            else {
                                continue;
                            };
                            thread_requests.lock().unwrap().push(RecordedRequest {
                                method: method.clone(),
                                target: target.clone(),
                                headers,
                                body,
                            });
                            let response = routes
                                .iter_mut()
                                .find(|item| item.method == method && item.target == target)
                                .and_then(|item| item.responses.pop_front())
                                .unwrap_or_else(|| {
                                    MockResponse::json(500, r#"{"error":"unexpected request"}"#)
                                });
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

    type HttpRequestParts = (String, String, Vec<(String, String)>, String);

    fn read_http_request(stream: &mut TcpStream) -> Option<HttpRequestParts> {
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
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let body = String::from_utf8_lossy(&data[head_end..total]).into_owned();
        Some((method, target, headers, body))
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

    fn channel(id: &str) -> NonZeroU64 {
        id.parse().unwrap()
    }

    fn bot_id() -> NonZeroU64 {
        BOT_ID.parse().unwrap()
    }

    fn payload() -> Value {
        Lobby::default().render("v1.2.10_1.104")
    }

    fn status_message(id: &str) -> String {
        let embeds = payload()["embeds"].clone();
        json!({"id": id, "author": {"id": BOT_ID}, "embeds": embeds}).to_string()
    }

    fn unrelated_message(id: &str) -> String {
        json!({"id": id, "author": {"id": BOT_ID}, "embeds": []}).to_string()
    }

    fn messages(items: &[String]) -> String {
        format!("[{}]", items.join(","))
    }

    fn user_route() -> MockRoute {
        route(
            "GET",
            "/users/@me",
            vec![MockResponse::json(200, format!(r#"{{"id":"{BOT_ID}"}}"#))],
        )
    }

    fn channel_target(channel_id: &str, suffix: &str) -> String {
        format!("/channels/{channel_id}{suffix}")
    }

    fn discord(server: &MockServer, channels: &[NonZeroU64]) -> Discord {
        let mut discord = Discord::new_with_base(TOKEN, channels, &server.base_url).unwrap();
        discord.api.retry_start = Duration::from_millis(5);
        discord
    }

    fn stored_discord(server: &MockServer, message_id: &str) -> Discord {
        let mut discord = discord(server, &[channel(CHANNEL_A)]);
        discord.bot_user_id = Some(bot_id());
        let publisher = discord.channels.first_mut().unwrap();
        publisher.message_id = Some(channel(message_id));
        publisher.must_reconcile = false;
        publisher.needs_pin = false;
        discord
    }

    #[test]
    fn status_marker_requires_own_author_and_three_embed_marker() {
        let payload = payload();
        let own = json!({
            "id": MESSAGE_A,
            "author": {"id": BOT_ID},
            "embeds": payload["embeds"].clone()
        });
        assert!(is_status_message(&own, bot_id()));

        let other_author = json!({
            "id": MESSAGE_A,
            "author": {"id": "123"},
            "embeds": payload["embeds"].clone()
        });
        assert!(!is_status_message(&other_author, bot_id()));

        let unrelated = json!({"id": MESSAGE_A, "author": {"id": BOT_ID}, "embeds": []});
        assert!(!is_status_message(&unrelated, bot_id()));

        let wrong_titles = json!({
            "id": MESSAGE_A,
            "author": {"id": BOT_ID},
            "embeds": [
                {"title": "a", "footer": {"text": "PULSAR v"}},
                {"title": "b", "footer": {"text": "PULSAR v"}},
                {"title": "c", "footer": {"text": "PULSAR v"}}
            ]
        });
        assert!(is_status_message(&wrong_titles, bot_id()));

        let no_footer = json!({
            "id": MESSAGE_A,
            "author": {"id": BOT_ID},
            "embeds": [
                {"title": "a"},
                {"title": "b"},
                {"title": "c"}
            ]
        });
        assert!(!is_status_message(&no_footer, bot_id()));
    }

    #[test]
    fn message_id_and_bot_user_id_validate_present_and_parse_string_ids() {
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
        assert_eq!(bot_user_id(&json!({"id": BOT_ID})).unwrap(), bot_id());
        assert!(matches!(
            bot_user_id(&json!({})),
            Err(DiscordError::MissingBotUserId)
        ));
        assert!(matches!(
            bot_user_id(&json!({"id": "bad"})),
            Err(DiscordError::InvalidBotUserId { .. })
        ));
    }

    #[test]
    fn new_rejects_invalid_token() {
        let error = Discord::new("bad\ntoken", &[channel(CHANNEL_A)]).unwrap_err();
        assert!(matches!(error, DiscordError::InvalidToken));
    }

    #[tokio::test]
    async fn retry_after_prefers_body_then_header_then_fallback() {
        let server = MockServer::start(vec![route(
            "GET",
            "/",
            vec![
                MockResponse::json(429, r#"{"retry_after":3.5}"#).with_header("Retry-After", "9"),
                MockResponse::json(429, r#"{"retry_after":"invalid"}"#)
                    .with_header("Retry-After", "4.5"),
                MockResponse::json(429, r"{}"),
                MockResponse::json(429, r#"{"retry_after":0.25}"#),
                MockResponse::json(429, r#"{"retry_after":0.01}"#),
                MockResponse::json(429, r#"{"retry_after":"invalid"}"#)
                    .with_header("Retry-After", "nonsense"),
                MockResponse::json(429, r#"{"retry_after":120}"#).with_header("Retry-After", "5"),
                MockResponse::json(429, r#"{"retry_after":"invalid"}"#)
                    .with_header("Retry-After", "120"),
            ],
        )]);
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for expected in [
            Duration::from_secs_f64(3.5),
            Duration::from_secs_f64(4.5),
            Duration::from_secs(5),
            Duration::from_secs_f64(0.25),
            MIN_RETRY_AFTER,
            Duration::from_secs(5),
            RETRY_MAX,
            RETRY_MAX,
        ] {
            let response = client.get(server.base_url.as_str()).send().await.unwrap();
            assert_eq!(retry_after(response).await, expected);
        }
    }

    #[tokio::test]
    async fn publish_uses_bot_auth_user_agent_and_redacts_token_and_creates_message() {
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![MockResponse::json(
                    200,
                    format!(r#"{{"id":"{MESSAGE_A}"}}"#),
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::empty(204)],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        let debug = format!("{discord:?}");
        assert!(!debug.contains(TOKEN));
        assert!(debug.contains("<redacted>"));

        let payload = payload();
        assert!(discord.publish(&payload).await.unwrap());

        let requests = server.requests();
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].target, "/users/@me");
        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].target, channel_target(CHANNEL_A, "/pins"));
        assert_eq!(
            requests[2].target,
            channel_target(CHANNEL_A, "/messages?limit=100")
        );
        assert_eq!(requests[3].method, "POST");
        assert_eq!(requests[3].target, channel_target(CHANNEL_A, "/messages"));
        assert_eq!(requests[4].method, "PUT");
        assert_eq!(
            requests[4].target,
            channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}"))
        );

        let expected_auth = format!("Bot {TOKEN}");
        for request in &requests {
            assert_eq!(
                request.header("authorization"),
                Some(expected_auth.as_str())
            );
            assert_eq!(request.header("user-agent"), Some(USER_AGENT));
        }

        let posted: Value = serde_json::from_str(&requests[3].body).unwrap();
        assert_eq!(posted["allowed_mentions"], json!({"parse": []}));
        assert_eq!(posted["embeds"].as_array().unwrap().len(), 3);
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
    }

    #[tokio::test]
    async fn unauthorized_error_redacts_token() {
        let server = MockServer::start(vec![route(
            "GET",
            "/users/@me",
            vec![MockResponse::json(401, r#"{"code":0}"#)],
        )]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        let error = discord.publish(&payload()).await.unwrap_err();
        assert!(matches!(error, DiscordError::Unauthorized { .. }));
        let text = error.to_string();
        let debug = format!("{error:?}");
        assert!(!text.contains(TOKEN));
        assert!(!debug.contains(TOKEN));
        let mut source = std::error::Error::source(&error);
        while let Some(current) = source {
            let mut detail = String::new();
            write!(&mut detail, "{current}").unwrap();
            assert!(!detail.contains(TOKEN));
            source = current.source();
        }
    }

    #[tokio::test]
    async fn startup_adopts_pinned_status_message() {
        let pinned = messages(&[unrelated_message("999"), status_message(MESSAGE_A)]);
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, pinned)],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![MockResponse::json(200, status_message(MESSAGE_A))],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].target, channel_target(CHANNEL_A, "/pins"));
        assert_eq!(requests[2].method, "PATCH");
        assert_eq!(
            requests[2].target,
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}"))
        );
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
    }

    #[tokio::test]
    async fn startup_adopts_history_status_message_and_pins_it() {
        let history = messages(&[unrelated_message("999"), status_message(MESSAGE_A)]);
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, history)],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::empty(204)],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![MockResponse::json(200, status_message(MESSAGE_A))],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[3].method, "PUT");
        assert_eq!(
            requests[3].target,
            channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}"))
        );
        assert_eq!(requests[4].method, "PATCH");
        assert_eq!(
            requests[4].target,
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}"))
        );
    }

    #[tokio::test]
    async fn edits_existing_stored_message() {
        let server = MockServer::start(vec![route(
            "PATCH",
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
            vec![MockResponse::json(200, status_message(MESSAGE_A))],
        )]);
        let mut discord = stored_discord(&server, MESSAGE_A);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "PATCH");
        assert_eq!(
            requests[0].target,
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}"))
        );
    }

    #[tokio::test]
    async fn patch_404_unknown_message_reconciles_without_duplicate() {
        let history = messages(&[status_message(MESSAGE_B)]);
        let server = MockServer::start(vec![
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![MockResponse::json(
                    404,
                    r#"{"code":10008,"message":"Unknown Message"}"#,
                )],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, history)],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_B}")),
                vec![MockResponse::empty(204)],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_B}")),
                vec![MockResponse::json(200, status_message(MESSAGE_B))],
            ),
        ]);
        let mut discord = stored_discord(&server, MESSAGE_A);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(requests.len(), 5);
        assert!(requests.iter().all(|request| request.method != "POST"));
        assert_eq!(requests[4].method, "PATCH");
        assert_eq!(
            requests[4].target,
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_B}"))
        );
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_B)));
    }

    #[tokio::test]
    async fn patch_404_unknown_message_creates_replacement_after_empty_reconcile() {
        let server = MockServer::start(vec![
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![MockResponse::json(
                    404,
                    r#"{"code":10008,"message":"Unknown Message"}"#,
                )],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![MockResponse::json(
                    200,
                    format!(r#"{{"id":"{MESSAGE_B}"}}"#),
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_B}")),
                vec![MockResponse::empty(204)],
            ),
        ]);
        let mut discord = stored_discord(&server, MESSAGE_A);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            1
        );
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_B)));
    }

    #[tokio::test]
    async fn ambiguous_create_reconciles_before_retrying_post() {
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]"), MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![
                    MockResponse::json(200, "[]"),
                    MockResponse::json(200, messages(&[status_message(MESSAGE_A)])),
                ],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![MockResponse::json(500, r#"{"message":"error"}"#)],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::empty(204)],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![MockResponse::json(200, status_message(MESSAGE_A))],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            1
        );
        assert!(requests.iter().any(|request| {
            request.method == "PATCH"
                && request.target == channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}"))
        }));
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
    }

    #[tokio::test]
    async fn exhausted_ambiguous_create_still_requires_reconciliation() {
        let mut routes = vec![user_route()];
        routes.push(route(
            "GET",
            channel_target(CHANNEL_A, "/pins"),
            (0..5).map(|_| MockResponse::json(200, "[]")).collect(),
        ));
        routes.push(route(
            "GET",
            channel_target(CHANNEL_A, "/messages?limit=100"),
            (0..5).map(|_| MockResponse::json(200, "[]")).collect(),
        ));
        routes.push(route(
            "POST",
            channel_target(CHANNEL_A, "/messages"),
            (0..5)
                .map(|_| MockResponse::json(500, r#"{"message":"error"}"#))
                .collect(),
        ));
        let server = MockServer::start(routes);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        let api = discord.api.clone();
        let mut publisher = discord.channels.remove(0);
        let error = publisher
            .publish(&api, bot_id(), &payload())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            DiscordError::RetryExhausted {
                action: DiscordAction::CreateMessage
            }
        ));
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            5
        );
        assert_eq!(publisher.message_id, None);
        assert!(publisher.must_reconcile);
    }

    #[tokio::test]
    async fn retries_transient_edit_failure_and_rate_limit() {
        let server = MockServer::start(vec![route(
            "PATCH",
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
            vec![
                MockResponse::json(500, r#"{"message":"error"}"#),
                MockResponse::json(429, r#"{"retry_after":0.05}"#).with_header("Retry-After", "9"),
                MockResponse::json(200, status_message(MESSAGE_A)),
            ],
        )]);
        let mut discord = stored_discord(&server, MESSAGE_A);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests.iter().all(|request| request.method == "PATCH"));
    }

    #[tokio::test]
    async fn bounded_transient_retries_return_typed_error() {
        let server = MockServer::start(vec![route(
            "PATCH",
            channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
            vec![
                MockResponse::json(500, r#"{"message":"error"}"#),
                MockResponse::json(500, r#"{"message":"error"}"#),
                MockResponse::json(500, r#"{"message":"error"}"#),
                MockResponse::json(500, r#"{"message":"error"}"#),
                MockResponse::json(500, r#"{"message":"error"}"#),
            ],
        )]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        let api = discord.api.clone();
        let mut publisher = discord.channels.remove(0);
        publisher.message_id = Some(channel(MESSAGE_A));
        publisher.must_reconcile = false;
        let error = publisher
            .publish(&api, bot_id(), &payload())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            DiscordError::RetryExhausted {
                action: DiscordAction::EditMessage
            }
        ));
        assert_eq!(server.requests().len(), 5);
    }

    #[tokio::test]
    async fn pin_permission_failure_does_not_block_edits_or_duplicate_posts() {
        let forbidden = r#"{"code":50013,"message":"Missing Permissions"}"#;
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![MockResponse::json(
                    200,
                    format!(r#"{{"id":"{MESSAGE_A}"}}"#),
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![
                    MockResponse::json(403, forbidden),
                    MockResponse::json(403, forbidden),
                    MockResponse::empty(204),
                ],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![
                    MockResponse::json(200, status_message(MESSAGE_A)),
                    MockResponse::json(200, status_message(MESSAGE_A)),
                ],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        assert!(discord.publish(&payload()).await.unwrap());
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
        assert!(discord.channels[0].needs_pin);

        assert!(discord.publish(&payload()).await.unwrap());
        assert!(discord.channels[0].needs_pin);

        assert!(discord.publish(&payload()).await.unwrap());
        assert!(!discord.channels[0].needs_pin);

        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "PUT")
                .count(),
            3
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "PATCH")
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn pin_404_unknown_message_reconciles_and_recreates() {
        let server = MockServer::start(vec![
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::json(
                    404,
                    r#"{"code":10008,"message":"Unknown Message"}"#,
                )],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![MockResponse::json(
                    200,
                    format!(r#"{{"id":"{MESSAGE_B}"}}"#),
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_B}")),
                vec![MockResponse::empty(204)],
            ),
        ]);
        let mut discord = stored_discord(&server, MESSAGE_A);
        discord.channels[0].needs_pin = true;
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            1
        );
        assert!(requests.iter().any(|request| {
            request.method == "PUT"
                && request.target == channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}"))
        }));
        assert!(requests.iter().any(|request| {
            request.method == "PUT"
                && request.target == channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_B}"))
        }));
        assert!(requests.iter().all(|request| request.method != "PATCH"));
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_B)));
        assert!(!discord.channels[0].needs_pin);
    }

    #[tokio::test]
    async fn pin_deleted_after_create_recreates_message() {
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]"), MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]"), MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![
                    MockResponse::json(200, format!(r#"{{"id":"{MESSAGE_A}"}}"#)),
                    MockResponse::json(200, format!(r#"{{"id":"{MESSAGE_B}"}}"#)),
                ],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::json(
                    404,
                    r#"{"code":10008,"message":"Unknown Message"}"#,
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_B}")),
                vec![MockResponse::empty(204)],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            2
        );
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_B)));
        assert!(!discord.channels[0].needs_pin);
    }

    #[tokio::test]
    async fn create_rate_limit_retries_and_creates_message() {
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![
                    MockResponse::json(429, r#"{"retry_after":0.01}"#),
                    MockResponse::json(200, format!(r#"{{"id":"{MESSAGE_A}"}}"#)),
                ],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::empty(204)],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        assert!(discord.publish(&payload()).await.unwrap());

        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            2
        );
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
        assert!(!discord.channels[0].needs_pin);
    }

    #[tokio::test]
    async fn delete_recovery_exhaustion_returns_typed_error() {
        let statuses = messages(&[status_message(MESSAGE_A)]);
        let server = MockServer::start(vec![
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                (0..5).map(|_| MockResponse::json(200, "[]")).collect(),
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                (0..5)
                    .map(|_| MockResponse::json(200, statuses.clone()))
                    .collect(),
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                (0..5).map(|_| MockResponse::empty(204)).collect(),
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                (0..5)
                    .map(|_| {
                        MockResponse::json(404, r#"{"code":10008,"message":"Unknown Message"}"#)
                    })
                    .collect(),
            ),
        ]);
        let mut discord = stored_discord(&server, MESSAGE_A);
        let api = discord.api.clone();
        let mut publisher = discord.channels.remove(0);
        let error = publisher
            .publish(&api, bot_id(), &payload())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            DiscordError::RetryExhausted {
                action: DiscordAction::EditMessage
            }
        ));
        let requests = server.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "PATCH")
                .count(),
            5
        );
        assert!(requests.iter().all(|request| request.method != "POST"));
        assert_eq!(publisher.message_id, None);
        assert!(publisher.must_reconcile);
    }

    #[tokio::test]
    async fn mid_run_unauthorized_is_propagated_after_preserving_channel_state() {
        let server = MockServer::start(vec![
            route(
                "PATCH",
                channel_target(CHANNEL_A, &format!("/messages/{MESSAGE_A}")),
                vec![MockResponse::json(401, r#"{"code":0}"#)],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_B, &format!("/messages/{MESSAGE_B}")),
                vec![MockResponse::json(200, status_message(MESSAGE_B))],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A), channel(CHANNEL_B)]);
        discord.bot_user_id = Some(bot_id());
        for (publisher, message_id) in discord.channels.iter_mut().zip([MESSAGE_A, MESSAGE_B]) {
            publisher.message_id = Some(channel(message_id));
            publisher.must_reconcile = false;
            publisher.needs_pin = false;
        }

        let error = discord.publish(&payload()).await.unwrap_err();
        assert!(matches!(error, DiscordError::Unauthorized { .. }));
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
        assert_eq!(discord.channels[1].message_id, Some(channel(MESSAGE_B)));
        assert_eq!(server.requests().len(), 2);
    }

    #[tokio::test]
    async fn missing_channel_is_typed_channel_not_found() {
        let server = MockServer::start(vec![route(
            "GET",
            channel_target(CHANNEL_A, "/pins"),
            vec![MockResponse::json(
                404,
                r#"{"code":10003,"message":"Unknown Channel"}"#,
            )],
        )]);
        let mut discord = discord(&server, &[channel(CHANNEL_A)]);
        let api = discord.api.clone();
        let mut publisher = discord.channels.remove(0);
        let error = publisher
            .publish(&api, bot_id(), &payload())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            DiscordError::ChannelNotFound { code: Some(10003) }
        ));
        assert_eq!(publisher.message_id, None);
        assert!(publisher.must_reconcile);
    }

    #[tokio::test]
    async fn multi_channel_fanout_isolates_failures_and_keeps_independent_state() {
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![
                    MockResponse::json(403, r#"{"code":50013,"message":"Missing Access"}"#),
                    MockResponse::json(200, "[]"),
                ],
            ),
            route(
                "GET",
                channel_target(CHANNEL_A, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_A, "/messages"),
                vec![MockResponse::json(
                    200,
                    format!(r#"{{"id":"{MESSAGE_A}"}}"#),
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_A, &format!("/pins/{MESSAGE_A}")),
                vec![MockResponse::empty(204)],
            ),
            route(
                "GET",
                channel_target(CHANNEL_B, "/pins"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "GET",
                channel_target(CHANNEL_B, "/messages?limit=100"),
                vec![MockResponse::json(200, "[]")],
            ),
            route(
                "POST",
                channel_target(CHANNEL_B, "/messages"),
                vec![MockResponse::json(
                    200,
                    format!(r#"{{"id":"{MESSAGE_B}"}}"#),
                )],
            ),
            route(
                "PUT",
                channel_target(CHANNEL_B, &format!("/pins/{MESSAGE_B}")),
                vec![MockResponse::empty(204)],
            ),
            route(
                "PATCH",
                channel_target(CHANNEL_B, &format!("/messages/{MESSAGE_B}")),
                vec![MockResponse::json(200, status_message(MESSAGE_B))],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A), channel(CHANNEL_B)]);
        assert!(discord.publish(&payload()).await.unwrap());

        let first = server.requests();
        assert_eq!(discord.channels[0].message_id, None);
        assert_eq!(discord.channels[1].message_id, Some(channel(MESSAGE_B)));
        assert!(first.iter().any(|request| request.method == "POST"
            && request.target == channel_target(CHANNEL_B, "/messages")));
        assert!(first.iter().all(|request| !(request.method == "POST"
            && request.target == channel_target(CHANNEL_A, "/messages"))));

        assert!(discord.publish(&payload()).await.unwrap());
        let requests = server.requests();
        assert_eq!(discord.channels[0].message_id, Some(channel(MESSAGE_A)));
        assert_eq!(discord.channels[1].message_id, Some(channel(MESSAGE_B)));
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST"
                    && request.target == channel_target(CHANNEL_A, "/messages"))
                .count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "POST"
                    && request.target == channel_target(CHANNEL_B, "/messages"))
                .count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method == "PATCH"
                    && request.target
                        == channel_target(CHANNEL_B, &format!("/messages/{MESSAGE_B}")))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn publish_returns_false_when_all_channels_fail() {
        let forbidden = r#"{"code":50013,"message":"Missing Access"}"#;
        let server = MockServer::start(vec![
            user_route(),
            route(
                "GET",
                channel_target(CHANNEL_A, "/pins"),
                vec![MockResponse::json(403, forbidden)],
            ),
            route(
                "GET",
                channel_target(CHANNEL_B, "/pins"),
                vec![MockResponse::json(403, forbidden)],
            ),
        ]);
        let mut discord = discord(&server, &[channel(CHANNEL_A), channel(CHANNEL_B)]);
        assert!(!discord.publish(&payload()).await.unwrap());
    }
}
