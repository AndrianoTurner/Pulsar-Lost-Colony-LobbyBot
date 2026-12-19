#![forbid(unsafe_code)]

mod api;
mod discord;
mod error;
mod lobby;
mod photon;
mod presence;

use std::{
    env,
    env::VarError,
    num::NonZeroU64,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::{ArgAction, Parser};
use error::{ConfigError, ConfigResult};
use lobby::Lobby;
use miette::{IntoDiagnostic, Result, WrapErr, miette};
use tokio::{
    fs,
    sync::watch,
    time::{Instant, sleep_until},
};
use tracing::warn;
use tracing_subscriber::{EnvFilter, fmt};

const COALESCE: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(
    name = "pulsar-lobby-bot",
    version,
    about = "Posts PULSAR: Lost Colony lobby listings to Discord channels"
)]
struct Config {
    /// Path to a file containing only the Discord bot token
    #[arg(long, env = "TOKEN_FILE", value_name = "PATH")]
    token_file: Option<PathBuf>,

    /// Photon app version expected by the relay
    #[arg(long, env = "GAME_VERSION", default_value = photon::DEFAULT_APP_VERSION)]
    game_version: String,

    /// Discord channel ID to publish to; repeat for multiple channels (or use comma-separated `CHANNEL_IDS`)
    #[arg(
        long = "channel-id",
        env = "CHANNEL_IDS",
        value_name = "ID",
        action = ArgAction::Append,
        required = true
    )]
    channel_ids: Vec<String>,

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

fn resolve_token_path(
    explicit: Option<PathBuf>,
    credentials_dir: Result<String, VarError>,
) -> ConfigResult<(PathBuf, bool)> {
    if let Some(path) = explicit {
        if blank_path(&path) {
            return Err(ConfigError::EmptyTokenFile);
        }
        return Ok((path, true));
    }

    let directory = match credentials_dir {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => return Err(ConfigError::EmptyCredentialsDirectory),
        Err(source) => return Err(ConfigError::MissingCredentialsDirectory { source }),
    };

    Ok((PathBuf::from(directory).join("token"), false))
}

fn parse_channel_id(raw: &str) -> ConfigResult<NonZeroU64> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ConfigError::InvalidChannelId);
    }
    raw.parse().map_err(|_| ConfigError::InvalidChannelId)
}

fn parse_channel_ids(raw: &[String]) -> ConfigResult<Vec<NonZeroU64>> {
    let mut ids = Vec::new();
    for entry in raw.iter().flat_map(|value| value.split(',')) {
        let id = parse_channel_id(entry.trim())?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Err(ConfigError::InvalidChannelId);
    }
    Ok(ids)
}

async fn read_token_credential(explicit: Option<PathBuf>) -> ConfigResult<String> {
    let (path, is_explicit) = resolve_token_path(explicit, env::var("CREDENTIALS_DIRECTORY"))?;

    let credential = fs::read_to_string(&path).await.map_err(|source| {
        if is_explicit {
            ConfigError::TokenFileRead {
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

    let token = credential.trim();

    if token.is_empty() {
        return Err(ConfigError::EmptyCredential { path });
    }
    Ok(token.to_owned())
}

#[tokio::main]
async fn main() -> Result<()> {
    miette::set_hook(Box::new(|_| {
        Box::new(miette::NarratableReportHandler::new())
    }))
    .map_err(|_| miette!("could not install error report handler"))?;

    let Config {
        token_file,
        game_version: version,
        channel_ids,
        proxy,
        listen_address,
    } = Config::parse();

    if version.trim().is_empty() || version.len() > 255 || version.contains(char::is_control) {
        Err(ConfigError::InvalidGameVersion)?;
    }

    let channel_ids = parse_channel_ids(&channel_ids)?;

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

    let token = read_token_credential(token_file).await?;
    let mut discord = discord::Discord::new(&token, &channel_ids)?;
    let desired_activity = presence::DesiredActivity::new();
    if let Err(error) = presence::spawn(token, desired_activity.clone()) {
        warn!(error = %error, "Discord Gateway presence failed to start");
    }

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
                let (payload, activity) = {
                    let lobby = regions.borrow_and_update();
                    (lobby.render(&version), lobby.presence_activity())
                };
                let published = discord.publish(&payload).await?;
                if published {
                    desired_activity.set(activity);
                }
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
    use std::{
        env::VarError,
        ffi::OsString,
        fmt::Write as _,
        fs as std_fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    use clap::{CommandFactory, FromArgMatches};

    fn test_command() -> clap::Command {
        Config::command()
            .mut_arg("token_file", |arg| arg.env(None))
            .mut_arg("channel_ids", |arg| arg.env(None))
            .mut_arg("listen_address", |arg| arg.env(None))
            .mut_arg("game_version", |arg| arg.env(None))
    }

    fn temp_path(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "pulsar-lobby-bot-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn channel_ids_parse_trim_reject_and_deduplicate_preserving_order() {
        let raw = vec![" 123 , 456 ".to_owned(), "123".to_owned(), "456".to_owned()];
        assert_eq!(
            parse_channel_ids(&raw).unwrap(),
            vec![NonZeroU64::new(123).unwrap(), NonZeroU64::new(456).unwrap()]
        );
        assert_eq!(
            parse_channel_ids(&["456,123,456".to_owned()]).unwrap(),
            vec![NonZeroU64::new(456).unwrap(), NonZeroU64::new(123).unwrap()]
        );

        for invalid in [
            vec![""],
            vec![" "],
            vec!["123,,456"],
            vec!["123,"],
            vec![",123"],
            vec!["0"],
            vec!["0123"],
            vec!["abc"],
            vec!["123/../x"],
            vec!["https://discord.com/channels/1/2"],
            vec!["18446744073709551616"],
        ] {
            let raw: Vec<String> = invalid.iter().map(|value| (*value).to_owned()).collect();
            assert!(
                matches!(parse_channel_ids(&raw), Err(ConfigError::InvalidChannelId)),
                "accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn cli_channel_ids_are_repeatable_and_old_flags_removed() {
        let matches = test_command()
            .try_get_matches_from([
                "pulsar-lobby-bot",
                "--channel-id",
                "123",
                "--channel-id",
                "456",
                "--token-file",
                "token",
            ])
            .unwrap();
        let config = Config::from_arg_matches(&matches).unwrap();
        assert_eq!(config.channel_ids, vec!["123".to_owned(), "456".to_owned()]);
        assert_eq!(config.token_file, Some(PathBuf::from("token")));

        let error = test_command()
            .try_get_matches_from(["pulsar-lobby-bot"])
            .unwrap_err();
        assert!(error.to_string().contains("--channel-id"));

        for flag in ["--state-directory", "--webhook-url-file"] {
            assert!(
                test_command()
                    .try_get_matches_from([
                        "pulsar-lobby-bot",
                        "--channel-id",
                        "123",
                        flag,
                        "value",
                    ])
                    .is_err(),
                "accepted obsolete flag {flag}"
            );
        }
    }

    #[test]
    fn token_path_uses_explicit_file_or_credentials_directory_token() {
        let explicit = PathBuf::from("/tmp/token");
        assert_eq!(
            resolve_token_path(Some(explicit.clone()), Err(VarError::NotPresent)).unwrap(),
            (explicit, true)
        );
        assert!(matches!(
            resolve_token_path(Some(PathBuf::from(" ")), Ok("/creds".to_owned())),
            Err(ConfigError::EmptyTokenFile)
        ));
        assert_eq!(
            resolve_token_path(None, Ok("/creds".to_owned())).unwrap(),
            (PathBuf::from("/creds/token"), false)
        );
        assert!(matches!(
            resolve_token_path(None, Err(VarError::NotPresent)),
            Err(ConfigError::MissingCredentialsDirectory { .. })
        ));
        assert!(matches!(
            resolve_token_path(None, Ok("  ".to_owned())),
            Err(ConfigError::EmptyCredentialsDirectory)
        ));
    }

    #[tokio::test]
    async fn read_token_credential_trims_and_rejects_empty_or_unreadable() {
        let path = temp_path("token-read");
        std_fs::write(&path, "  bot-secret-token \n").unwrap();
        assert_eq!(
            read_token_credential(Some(path.clone())).await.unwrap(),
            "bot-secret-token"
        );

        std_fs::write(&path, " \n\t").unwrap();
        assert!(matches!(
            read_token_credential(Some(path.clone())).await,
            Err(ConfigError::EmptyCredential { .. })
        ));

        std_fs::remove_file(&path).unwrap();
        assert!(matches!(
            read_token_credential(Some(path)).await,
            Err(ConfigError::TokenFileRead { .. })
        ));
        assert!(matches!(
            read_token_credential(Some(PathBuf::from(" "))).await,
            Err(ConfigError::EmptyTokenFile)
        ));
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
