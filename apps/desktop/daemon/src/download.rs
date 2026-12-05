//! Import a public HTTPS file into the calling agent's workspace.

use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use cap_std::fs::{Dir, OpenOptions};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT_ENCODING, LOCATION};
use reqwest::{Client, Response, StatusCode, Url};
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use wakefold::{RunWorkspace, Tool, ToolContext, ToolError, ToolSpec};

use crate::{DaemonError, config::RegisteredSkill, files, private_workspace};

pub(crate) const SKILL: &str = "workspace";
pub(crate) const TOOL: &str = "workspace.download_file";
const MAX_URL_LENGTH: usize = 8192;
const MAX_REDIRECTS: usize = 5;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DownloadArgs {
    /// Direct public HTTPS URL for the file.
    url: String,
    /// New file path, including the filename, relative to your agent workspace.
    path: String,
}

pub(crate) fn skill() -> Result<RegisteredSkill, DaemonError> {
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .dns_resolver(PublicDns)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    Ok(RegisteredSkill {
        description: "Download public HTTPS files into your agent workspace".into(),
        tools: vec![Box::new(DownloadFile(client))],
    })
}

struct DownloadFile(Client);

#[async_trait]
impl Tool for DownloadFile {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "download_file",
            "Download a file of up to 64 MiB from a public HTTPS URL. Choose a new path relative to your agent workspace. Creates parent folders as needed. Returns the path, byte count, and publish_path for artifacts.publish.",
            schema_for!(DownloadArgs).to_value(),
        )
    }

    async fn call(&self, _: &Value) -> Result<Value, ToolError> {
        Err(ToolError::new("Downloads require an agent workspace"))
    }

    async fn call_with_context(
        &self,
        context: ToolContext,
        arguments: &Value,
    ) -> Result<Value, ToolError> {
        let workspace = context
            .workspace()
            .ok_or_else(|| ToolError::new("Missing agent workspace"))?;
        let result = match DownloadArgs::deserialize(arguments) {
            Ok(args) => self.download(workspace, args).await,
            Err(_) => Err("Provide a URL and a new workspace-relative file path".into()),
        };
        Ok(result.unwrap_or_else(|error| json!({"error": error.to_string()})))
    }
}

impl DownloadFile {
    async fn download(
        &self,
        workspace: &RunWorkspace,
        args: DownloadArgs,
    ) -> Result<Value, DaemonError> {
        let url = public_url(&args.url)?;
        let workspace = workspace.clone();
        let (destination, stage, output) =
            tokio::task::spawn_blocking(move || Destination::prepare(&workspace, args.path))
                .await??;
        let bytes = tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
            let response = self.fetch(url).await?;
            save_body(response, output, MAX_BYTES).await
        })
        .await
        .map_err(|_| "Download timed out after 60 seconds")??;
        tokio::task::spawn_blocking(move || destination.commit(stage, bytes)).await?
    }

    async fn fetch(&self, mut url: Url) -> Result<Response, DaemonError> {
        let mut redirects_left = MAX_REDIRECTS;
        loop {
            let response = self
                .0
                .get(url.clone())
                .header(ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(safe_request_error)?;
            match response.status() {
                StatusCode::OK => return Ok(response),
                StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT => {
                    redirects_left = redirects_left
                        .checked_sub(1)
                        .ok_or("Download exceeded the redirect limit")?;
                    url = redirect_url(&url, &response)?;
                }
                status => {
                    return Err(format!("Download server returned HTTP {}", status.as_u16()).into());
                }
            }
        }
    }
}

fn redirect_url(base: &Url, response: &Response) -> Result<Url, DaemonError> {
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|header| header.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= MAX_URL_LENGTH)
        .ok_or("Download redirect has no valid location")?;
    let next = base
        .join(location)
        .map_err(|_| "Invalid download redirect URL")?;
    public_url(next.as_str())
}

fn safe_request_error(error: reqwest::Error) -> DaemonError {
    // Request errors can include the URL, which may contain a signed query string.
    if error.is_timeout() {
        "Download request timed out".into()
    } else {
        "Could not download from the requested public HTTPS URL".into()
    }
}

fn public_url(raw: &str) -> Result<Url, DaemonError> {
    let invalid = "Provide a public HTTPS URL without embedded credentials";
    if raw.len() > MAX_URL_LENGTH {
        return Err(invalid.into());
    }
    let mut url = Url::parse(raw).map_err(|_| invalid)?;
    let host = url.host_str().ok_or(invalid)?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid.into());
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse() {
        if !is_public(ip) {
            return Err(invalid.into());
        }
    } else {
        let host = host.trim_end_matches('.');
        if !host.contains('.')
            || [".localhost", ".local", ".internal", ".home.arpa"]
                .iter()
                .any(|suffix| host.ends_with(suffix))
            || host == "home.arpa"
        {
            return Err(invalid.into());
        }
    }
    url.set_fragment(None);
    Ok(url)
}

fn is_public(ip: IpAddr) -> bool {
    // IANA special-purpose and multicast ranges are outside this tool's scope.
    match ip {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            // Restrict IPv6 to global unicast and exclude transition and special-purpose blocks.
            matches!(first, 0x2000..=0x3fff)
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0x0fff)
                )
        }
    }
}

struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            // Pass only checked addresses to the connector so it cannot re-resolve the host.
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| is_public(address.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(io::Error::other("Host has no public IP address").into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

async fn save_body(
    mut response: Response,
    mut output: tokio::fs::File,
    limit: usize,
) -> Result<usize, DaemonError> {
    let too_large = || format!("Download exceeds the {limit}-byte limit");
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large().into());
    }
    let mut bytes = 0;
    while let Some(chunk) = response.chunk().await.map_err(safe_request_error)? {
        if chunk.len() > limit - bytes {
            return Err(too_large().into());
        }
        output.write_all(&chunk).await?;
        bytes += chunk.len();
    }
    output.flush().await?;
    output.sync_all().await?;
    Ok(bytes)
}

struct Destination {
    agent: Dir,
    path: String,
    publish_path: PathBuf,
}

impl Destination {
    fn prepare(
        workspace: &RunWorkspace,
        path: String,
    ) -> Result<(Self, StagedDownload, tokio::fs::File), DaemonError> {
        let agent = files::open_agent(workspace)?;
        match files::parent(&agent, &path, false) {
            Ok((parent, name)) => match parent.symlink_metadata(name) {
                Ok(_) => return Err("Destination already exists. Choose a new path".into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
        let destination = Self {
            agent,
            publish_path: workspace.agent_relative_directory().join(&path),
            path,
        };
        let (stage, output) = StagedDownload::create(private_workspace::open(workspace)?)?;
        Ok((destination, stage, output))
    }

    fn commit(self, stage: StagedDownload, bytes: usize) -> Result<Value, DaemonError> {
        let (_, _lock) = files::lock_workspace(&stage.private)?;
        let (parent, name) = files::parent(&self.agent, &self.path, true)?;
        match stage.private.hard_link(&stage.name, &parent, name) {
            Ok(()) => {
                Ok(json!({"path": self.path, "bytes": bytes, "publish_path": self.publish_path}))
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Err("Destination already exists. Choose a new path".into())
            }
            Err(error) => Err(error.into()),
        }
    }
}

struct StagedDownload {
    private: Dir,
    name: String,
}

impl StagedDownload {
    fn create(private: Dir) -> Result<(Self, tokio::fs::File), DaemonError> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| "Could not create a staging filename")?;
        let name = format!("download-{:032x}.tmp", u128::from_ne_bytes(random));
        let file = private.open_with(&name, OpenOptions::new().write(true).create_new(true))?;
        Ok((
            Self { private, name },
            tokio::fs::File::from_std(file.into_std()),
        ))
    }
}

impl Drop for StagedDownload {
    fn drop(&mut self) {
        let _ = self.private.remove_file(&self.name);
    }
}

#[cfg(test)]
mod tests;
