//! Supervise a native OpenConnector process through a daemon-owned pipe.

use std::ffi::OsStr;
use std::fs::{DirBuilder, File, TryLockError};
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};

use crate::DaemonError;

pub(crate) const SUPERVISE: &str = "__supervise-openconnector";
const READY: &str = "openconnector-ready";
const START_TIMEOUT: Duration = Duration::from_secs(35);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const LOCK_TIMEOUT: Duration = Duration::from_secs(8);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(150);
const ADMIN_TOKEN_ENV: &str = "OOMOL_CONNECT_ADMIN_TOKEN";
const ENCRYPTION_KEY_ENV: &str = "OOMOL_CONNECT_ENCRYPTION_KEY";
const HOST_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "SystemRoot",
    "WINDIR",
    "TEMP",
    "TMP",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    executable: Option<PathBuf>,
    #[serde(default = "default_port")]
    port: NonZeroU16,
}

pub(crate) fn installed_config() -> Option<Config> {
    // A missing setting uses the locally installed binary. Explicit JSON null disables it.
    Some(Config {
        executable: None,
        port: default_port(),
    })
}

fn default_port() -> NonZeroU16 {
    NonZeroU16::new(3000).expect("the default port is nonzero")
}

impl Config {
    pub(crate) async fn start(
        self,
        config_directory: &Path,
        state_directory: &Path,
    ) -> Result<Option<Companion>, DaemonError> {
        if let Some(executable) = self.executable {
            if executable.as_os_str().is_empty() {
                return Err("Enter the OpenConnector executable path".into());
            }
            let executable = if executable.is_relative() && executable.components().count() > 1 {
                config_directory.join(executable)
            } else {
                executable
            };
            return Companion::start(&executable, self.port, state_directory)
                .await
                .map(Some);
        }

        let executable = config_directory
            .join("openconnector")
            .join(format!("open-connector{}", std::env::consts::EXE_SUFFIX));
        if !executable.is_file() {
            return Ok(None);
        }
        match Companion::start(&executable, self.port, state_directory).await {
            Ok(companion) => Ok(Some(companion)),
            Err(error) => {
                tracing::warn!(%error, "could not start the installed OpenConnector companion");
                Ok(None)
            }
        }
    }
}

pub(crate) struct Companion {
    supervisor: Child,
    port: NonZeroU16,
}

impl Companion {
    async fn start(
        executable: &Path,
        port: NonZeroU16,
        state_directory: &Path,
    ) -> Result<Self, DaemonError> {
        let data_directory = state_directory.join("openconnector");
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(SUPERVISE)
            .arg(executable)
            .arg(&data_directory)
            .arg(port.to_string())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // Keep daemon and MCP secrets out of the companion environment.
        for key in HOST_ENV
            .iter()
            .copied()
            .chain([ADMIN_TOKEN_ENV, ENCRYPTION_KEY_ENV])
        {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        // The daemon handles terminal signals and closes the supervision pipe.
        #[cfg(unix)]
        command.process_group(0);

        let mut companion = Self {
            supervisor: command.spawn()?,
            port,
        };
        let mut ready = String::new();
        let output = companion
            .supervisor
            .stdout
            .take()
            .expect("supervisor stdout is piped");
        let mut reader = BufReader::new(output);
        let result = timeout(START_TIMEOUT, reader.read_line(&mut ready)).await;
        if matches!(result, Ok(Ok(_))) && ready.trim() == READY {
            tracing::info!(port = port.get(), "OpenConnector ready");
            return Ok(companion);
        }
        companion.stop().await;
        match result {
            Err(_) => Err("OpenConnector startup timed out. See the daemon log".into()),
            Ok(Err(error)) => Err(error.into()),
            Ok(Ok(_)) => {
                Err("OpenConnector exited before it became healthy. See the daemon log".into())
            }
        }
    }

    pub(crate) fn manager(
        &self,
        config: &Path,
        state: &Path,
    ) -> Result<crate::api::connections::Manager, DaemonError> {
        let admin = Credentials::load(&state.join("openconnector"))?.admin_token;
        crate::api::connections::Manager::new(config, state, self.port.get(), admin)
    }

    pub(crate) async fn stop(mut self) {
        // EOF also reaches the supervisor if the daemon dies before shutdown.
        drop(self.supervisor.stdin.take());
        match timeout(STOP_TIMEOUT, self.supervisor.wait()).await {
            Ok(Ok(status)) if status.success() => {}
            Ok(Ok(status)) => tracing::warn!(%status, "OpenConnector supervisor exited"),
            Ok(Err(error)) => tracing::warn!(%error, "could not wait for OpenConnector"),
            Err(_) => tracing::warn!("OpenConnector is still shutting down"),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Credentials {
    admin_token: String,
    encryption_key: String,
}

impl Credentials {
    fn load(directory: &Path) -> Result<Self, DaemonError> {
        let path = directory.join("credentials.json");
        let saved =
            match File::open(&path) {
                Ok(file) => Some(serde_json::from_reader::<_, Self>(file).map_err(|_| {
                    format!("invalid OpenConnector credentials at {}", path.display())
                })?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
        match (
            std::env::var(ADMIN_TOKEN_ENV),
            std::env::var(ENCRYPTION_KEY_ENV),
        ) {
            (Ok(admin_token), Ok(encryption_key))
                if !admin_token.trim().is_empty() && !encryption_key.trim().is_empty() =>
            {
                if saved
                    .as_ref()
                    .is_some_and(|saved| saved.encryption_key != encryption_key)
                {
                    return Err(
                        "OpenConnector environment encryption key differs from the saved key"
                            .into(),
                    );
                }
                return Ok(Self {
                    admin_token,
                    encryption_key,
                });
            }
            (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent)) => {}
            _ => {
                return Err(format!(
                    "Provide both {ADMIN_TOKEN_ENV} and {ENCRYPTION_KEY_ENV} or leave both unset"
                )
                .into());
            }
        }
        if let Some(saved) = saved {
            if saved.admin_token.trim().is_empty() || saved.encryption_key.trim().is_empty() {
                return Err(
                    "OpenConnector credentials contain an empty token or encryption key".into(),
                );
            }
            return Ok(saved);
        }
        // An existing database may have been encrypted with an operator-supplied key.
        if directory.join("connect.sqlite").try_exists()? {
            return Err(format!("OpenConnector already has a database. Restore its credentials or provide {ADMIN_TOKEN_ENV} and {ENCRYPTION_KEY_ENV}").into());
        }

        let credentials = Self {
            admin_token: random_secret()?,
            encryption_key: random_secret()?,
        };
        let mut staging = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut staging, &credentials)?;
        staging.as_file().sync_all()?;
        staging
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        Ok(credentials)
    }
}

pub(crate) fn random_secret() -> Result<String, DaemonError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("could not generate OpenConnector credentials: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) async fn supervise(
    executable: &OsStr,
    data_directory: &Path,
    port: NonZeroU16,
) -> Result<(), DaemonError> {
    let (closed, mut parent) = oneshot::channel();
    // A dedicated thread lets the supervisor exit on child failure even with
    // an open daemon pipe. Tokio stdin would block its runtime shutdown.
    std::thread::Builder::new()
        .name("openconnector-owner".into())
        .spawn(move || {
            let _ = io::stdin().lock().read_exact(&mut [0]);
            let _ = closed.send(());
        })?;

    let _lock = tokio::select! {
        lock = lock_data(data_directory) => lock?,
        _ = &mut parent => return Ok(()),
    };
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port.get()))
        .await
        .map_err(|error| format!("OpenConnector cannot bind loopback port {port}: {error}"))?;
    drop(listener);

    let credentials = Credentials::load(data_directory)?;
    let mut child = Command::new(executable)
        .env("HOST", "127.0.0.1")
        .env("PORT", port.to_string())
        .env("OOMOL_CONNECT_ORIGIN", format!("http://localhost:{port}"))
        .env("OOMOL_CONNECT_DATA_DIR", data_directory)
        .env(ADMIN_TOKEN_ENV, credentials.admin_token)
        .env(ENCRYPTION_KEY_ENV, credentials.encryption_key)
        .stdin(Stdio::null())
        .stdout(Stdio::from(io::stderr()))
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            format!(
                "could not launch OpenConnector at {}: {error}",
                Path::new(executable).display()
            )
        })?;

    let result = async {
        tokio::select! {
            biased;
            _ = &mut parent => return Ok(()),
            status = child.wait() => return Err(format!("OpenConnector exited with {}", status?).into()),
            health = wait_for_health(port) => health?,
        }
        if let Some(status) = child.try_wait()? {
            return Err(format!("OpenConnector exited with {status}").into());
        }
        writeln!(io::stdout().lock(), "{READY}")?;
        tokio::select! {
            _ = &mut parent => Ok(()),
            status = child.wait() => Err(format!("OpenConnector exited with {}", status?).into()),
        }
    }.await;
    let shutdown = stop_process(&mut child).await;
    result.and(shutdown)
}

async fn lock_data(directory: &Path) -> Result<File, DaemonError> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("companion.lock"))?;
    timeout(LOCK_TIMEOUT, async {
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => sleep(POLL).await,
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await
    .map_err(|_| "previous OpenConnector process is still using its data directory")?
}

async fn stop_process(child: &mut Child) -> Result<(), DaemonError> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let pid = libc::pid_t::try_from(pid)?;
        // SAFETY: `child` owns this spawned process and it has not been reaped.
        if unsafe { libc::kill(pid, libc::SIGTERM) } == 0
            && let Ok(result) = timeout(Duration::from_secs(5), child.wait()).await
        {
            result?;
            return Ok(());
        }
    }
    child.kill().await?;
    Ok(())
}

#[derive(Deserialize)]
struct Health {
    ok: bool,
}

async fn wait_for_health(port: NonZeroU16) -> Result<(), DaemonError> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/health");
    timeout(HEALTH_TIMEOUT, async {
        loop {
            if let Ok(response) = http.get(&url).send().await
                && response.status().is_success()
                && let Ok(Health { ok: true }) = response.json().await
            {
                break;
            }
            sleep(POLL).await;
        }
    })
    .await
    .map_err(|_| format!("OpenConnector did not become healthy at {url}"))?;
    Ok(())
}
