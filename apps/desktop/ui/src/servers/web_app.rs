//! Serve only the selected app snapshot on a private local preview origin.

use std::{
    collections::HashMap,
    io::{Cursor, Read},
    net::Ipv4Addr,
    sync::{Arc, RwLock},
};

use anyhow::{Result, ensure};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use tokio::{net::TcpListener, sync::oneshot};
use uuid::Uuid;
use zip::ZipArchive;

pub(crate) const FILENAME: &str = "webapp.wakefold.zip";
pub(crate) const MAX_BYTES: usize = 32 * 1024 * 1024;

// Scripts and resources can reach the preview's own assets. The origin serves no daemon
// API, uses no cookies, and cannot access the client filesystem or another app's bundle.
const POLICY: &str = "sandbox allow-scripts allow-same-origin allow-forms; default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' data: blob:; connect-src 'self'; object-src 'none'; base-uri 'none'; worker-src 'none'; frame-src 'none'; form-action 'self'; frame-ancestors 'none'";

pub(super) struct AppFiles(HashMap<String, Bytes>);

impl AppFiles {
    pub(super) fn read(bundle: Vec<u8>) -> Result<Self> {
        ensure!(bundle.len() <= MAX_BYTES, "App archive is too large");
        let mut archive = ZipArchive::new(Cursor::new(bundle))?;
        ensure!(archive.len() <= 1024, "App archive contains too many files");
        let mut files = HashMap::new();
        let mut remaining = MAX_BYTES;
        for index in 0..archive.len() {
            let entry = archive.by_index(index)?;
            let name = entry.name()?.into_owned();
            if name.starts_with("source/") {
                continue;
            }
            ensure!(
                valid_path(&name) && entry.is_file() && !entry.is_symlink(),
                "Invalid file in app archive"
            );
            ensure!(entry.size() <= remaining as u64, "App archive is too large");
            let mut content = Vec::new();
            entry.take(remaining as u64 + 1).read_to_end(&mut content)?;
            ensure!(content.len() <= remaining, "App archive is too large");
            remaining -= content.len();
            ensure!(
                files.insert(name, Bytes::from(content)).is_none(),
                "Duplicate app filename"
            );
        }
        ensure!(
            files.get("index.html").is_some_and(|html| !html.is_empty()),
            "App archive lacks index.html"
        );
        Ok(Self(files))
    }
}

fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '%', '?', '#'])
                && !part.chars().any(char::is_control)
        })
}

#[derive(Clone)]
struct Site {
    host: String,
    prefix: String,
    files: Arc<RwLock<AppFiles>>,
}

pub(super) struct WebApp {
    entry: String,
    site: Site,
    _close: oneshot::Sender<()>,
}

impl std::fmt::Debug for WebApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebApp").finish_non_exhaustive()
    }
}

impl WebApp {
    pub(super) async fn start(files: AppFiles) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let site = Site {
            host: listener.local_addr()?.to_string(),
            prefix: format!("/{}/", Uuid::new_v4()),
            files: Arc::new(RwLock::new(files)),
        };
        let entry = format!("http://{}{}", site.host, site.prefix);
        let router = Router::new().fallback(serve).with_state(site.clone());
        let (close, closed) = oneshot::channel();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = closed.await;
                })
                .await;
        });
        Ok(Self {
            entry,
            site,
            _close: close,
        })
    }

    pub(super) fn url(&self) -> &str {
        &self.entry
    }

    pub(super) fn replace(&self, files: AppFiles) {
        *self
            .site
            .files
            .write()
            .expect("preview file lock is poisoned") = files;
    }
}

async fn serve(State(site): State<Site>, request: Request) -> Response {
    if !request
        .headers()
        .get(header::HOST)
        .is_some_and(|host| host == site.host.as_str())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Some(path) = request.uri().path().strip_prefix(&site.prefix) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(decoded) = percent_decode_str(path).decode_utf8() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = match decoded.as_ref() {
        "" => "index.html".to_owned(),
        p if p.ends_with('/') => format!("{p}index.html"),
        p => p.to_owned(),
    };
    if !valid_path(&path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let files = site.files.read().expect("preview file lock is poisoned");
    let Some(content) = files.0.get(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = if path.ends_with(".mjs") {
        "text/javascript"
    } else {
        mime_guess::from_path(&path)
            .first_raw()
            .unwrap_or("application/octet-stream")
    };
    let length = content.len();
    let body = if *request.method() == Method::HEAD {
        Body::empty()
    } else {
        Body::from(content.clone())
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
            (
                header::HeaderName::from_static("permissions-policy"),
                "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
            ),
            (header::CONTENT_LENGTH, &length.to_string()),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn snapshot(script: &str) -> Result<AppFiles> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        for (path, text) in [
            (
                "index.html",
                "<script type='module' src='./assets/app.mjs'></script>",
            ),
            ("assets/app.mjs", script),
            ("source/App.svelte", "<h1>Editable source</h1>"),
        ] {
            archive.start_file(
                path,
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
            )?;
            archive.write_all(text.as_bytes())?;
        }
        AppFiles::read(archive.finish()?.into_inner())
    }

    #[tokio::test]
    async fn app_preview_serves_assets_and_reloads_on_the_same_origin() -> Result<()> {
        let draft = WebApp::start(snapshot("first")?).await?;
        let published = WebApp::start(snapshot("first")?).await?;
        assert_ne!(draft.site.host, published.site.host);
        let client = reqwest::Client::builder().no_proxy().build()?;
        let draft_script = format!("{}assets/app.mjs", draft.url());
        let response = client.get(&draft_script).send().await?.error_for_status()?;
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/javascript");
        assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], POLICY);
        assert_eq!(response.text().await?, "first");

        draft.replace(snapshot("revised")?);
        assert_eq!(
            client.get(draft_script).send().await?.text().await?,
            "revised"
        );
        assert_eq!(
            client
                .get(format!("{}assets/app.mjs", published.url()))
                .send()
                .await?
                .text()
                .await?,
            "first"
        );
        for url in [
            format!("{}source/App.svelte", draft.url()),
            format!("http://{}/index.html", draft.site.host),
        ] {
            assert_eq!(
                client.get(url).send().await?.status(),
                StatusCode::NOT_FOUND
            );
        }
        Ok(())
    }
}
