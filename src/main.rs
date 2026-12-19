#![forbid(unsafe_code)]

mod api;
mod discord;
mod error;
mod lobby;
mod photon;

use std::{
    env,
    env::VarError,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::Parser;
use error::{ConfigError, ConfigResult};
use lobby::Lobby;
use miette::{IntoDiagnostic, Result, WrapErr, miette};
use tokio::{
    fs,
    sync::watch,
    time::{Instant, sleep_until},
};
use tracing_subscriber::{EnvFilter, fmt};

const COALESCE: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(
    name = "pulsar-lobby-bot",
    version,
    about = "Posts PULSAR: Lost Colony lobby listings to a Discord webhook"
)]
struct Config {
    /// Path to a file containing only the Discord webhook URL
    #[arg(long, env = "WEBHOOK_URL_FILE", value_name = "PATH")]
    webhook_url_file: Option<PathBuf>,

    /// Photon app version expected by the relay
    #[arg(long, env = "GAME_VERSION", default_value = photon::DEFAULT_APP_VERSION)]
    game_version: String,

    /// Directory for persistent Discord message state
    #[arg(long, env = "STATE_DIRECTORY", value_name = "DIR")]
    state_directory: PathBuf,

    /// Optional HTTP CONNECT proxy URL (http://[user:pass@]host[:port]); overrides `PHOTON_PROXY`; unset connects directly
    #[arg(long, value_name = "URL")]
    proxy: Option<String>,

    /// Address for the unauthenticated public rooms HTTP API; disabled unless set
    #[arg(long, env = "LISTEN_ADDRESS", value_name = "ADDR")]
    listen_address: Option<String>,
}

fn blank_path(path: &Path) -> bool {
    path.to_str().is_some_and(|value| value.trim().is_empty())
}

fn read_proxy_env(raw: Result<String, VarError>) -> ConfigResult<Option<String>> {
    match raw {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(ConfigError::NonUnicodeProxy),
    }
}

fn required(
    name: &str,
    missing: impl FnOnce(VarError) -> ConfigError,
    empty: ConfigError,
) -> ConfigResult<String> {
    let value = env::var(name).map_err(missing)?;
    if value.trim().is_empty() {
        return Err(empty);
    }
    Ok(value)
}

async fn read_webhook_credential(explicit: Option<PathBuf>) -> ConfigResult<String> {
    let (path, is_explicit) = if let Some(path) = explicit {
        if blank_path(&path) {
            return Err(ConfigError::EmptyWebhookUrlFile);
        }
        (path, true)
    } else {
        let directory = PathBuf::from(required(
            "CREDENTIALS_DIRECTORY",
            |source| ConfigError::MissingCredentialsDirectory { source },
            ConfigError::EmptyCredentialsDirectory,
        )?);
        (directory.join("webhook"), false)
    };

    let credential = fs::read_to_string(&path).await.map_err(|source| {
        if is_explicit {
            ConfigError::WebhookFileRead {
                path: path.clone(),
                source,
            }
        } else {
            ConfigError::CredentialRead {
                path: path.clone(),
                source,
            }
        }
    })?;

    let url = credential.trim();

    if url.is_empty() {
        return Err(ConfigError::EmptyCredential { path });
    }
    Ok(url.to_owned())
}

#[tokio::main]
async fn main() -> Result<()> {
    miette::set_hook(Box::new(|_| {
        Box::new(miette::NarratableReportHandler::new())
    }))
    .map_err(|_| miette!("could not install error report handler"))?;

    let Config {
        webhook_url_file,
        game_version: version,
        state_directory,
        proxy,
        listen_address,
    } = Config::parse();

    if version.trim().is_empty() || version.len() > 255 || version.contains(char::is_control) {
        Err(ConfigError::InvalidGameVersion)?;
    }

    if blank_path(&state_directory) {
        Err(ConfigError::EmptyStateDirectory)?;
    }

    let env_proxy = if proxy.is_none() {
        read_proxy_env(env::var("PHOTON_PROXY"))?
    } else {
        None
    };
    let proxy = photon::resolve_proxy(proxy.as_deref(), env_proxy.as_deref())
        .map_err(|source| ConfigError::InvalidProxy { source })?;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let listener = match listen_address.as_deref() {
        Some(address) => {
            Some(
                api::bind(address)
                    .await
                    .map_err(|source| ConfigError::BindListenAddress {
                        address: address.to_owned(),
                        source,
                    })?,
            )
        }
        None => None,
    };

    fs::create_dir_all(&state_directory)
        .await
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "cannot create state directory {}; check that the service can write to it",
                state_directory.display()
            )
        })?;

    let mut discord = {
        let url = read_webhook_credential(webhook_url_file).await?;
        discord::Discord::new(&url, &state_directory).await?
    };

    let (updates, mut regions) = watch::channel(Lobby::default());
    let api_lobby = listener.as_ref().map(|_| updates.subscribe());

    photon::spawn_regions(&updates, &photon::Config::new(version.clone(), proxy))?;
    drop(updates);
    if let (Some(listener), Some(lobby)) = (listener, api_lobby) {
        api::spawn(listener, version.clone(), lobby);
    }

    // Refresh even a quiet lobby to detect deletion of the Discord message.
    let mut deadline = Instant::now() + COALESCE;
    loop {
        tokio::select! {
            biased;

            () = sleep_until(deadline) => {
                let payload = regions.borrow_and_update().render(&version);
                discord.publish(payload).await?;
                deadline = Instant::now() + Duration::from_secs(60);
            }

            result = regions.changed() => {
                result
                    .into_diagnostic()
                    .wrap_err("Photon region tasks stopped unexpectedly")?;
                deadline = deadline.min(Instant::now() + COALESCE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{env::VarError, ffi::OsString, fmt::Write as _};

    use super::*;

    use clap::{CommandFactory, FromArgMatches};

    #[test]
    fn listen_address_is_none_when_absent() {
        let matches = Config::command()
            .mut_arg("listen_address", |arg| arg.env(None))
            .try_get_matches_from(["pulsar-lobby-bot", "--state-directory", "state"])
            .unwrap();
        let config = Config::from_arg_matches(&matches).unwrap();
        assert_eq!(config.listen_address, None);
    }

    #[test]
    fn non_unicode_proxy_error_redacts_raw_value() {
        let sentinel = "http://user:proxy-secret@proxy.invalid";
        let error = read_proxy_env(Err(VarError::NotUnicode(OsString::from(sentinel))))
            .expect_err("non-Unicode proxy env must fail");
        let message = error.to_string();
        assert!(!message.contains(sentinel));
        assert!(!message.contains("proxy-secret"));
        let mut source = std::error::Error::source(&error);
        while let Some(current) = source {
            let mut text = String::new();
            write!(&mut text, "{current}").unwrap();
            assert!(!text.contains("proxy-secret"));
            source = current.source();
        }
    }
}
