//! Serve only the selected app snapshot on a private local preview origin.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{self, Cursor, Read},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use anyhow::{Context as _, Result, ensure};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use tokio::{
    net::TcpListener,
    sync::{Mutex, oneshot},
};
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

#[derive(Serialize, PartialEq, Eq, Hash)]
pub(super) struct AppId {
    pub(super) server: String,
    pub(super) chat: Uuid,
    pub(super) target: AppTarget,
}

#[derive(Serialize, PartialEq, Eq, Hash)]
pub(super) enum AppTarget {
    Draft { agent: i64, id: String },
    Artifact(i64),
}

#[derive(Clone)]
pub(super) struct AppPreviews {
    registry: Option<PathBuf>,
    origins: Arc<Mutex<HashMap<AppId, Arc<PreviewOrigin>>>>,
}

impl AppPreviews {
    pub(super) fn new(settings_directory: Option<&Path>) -> Self {
        Self {
            registry: settings_directory.map(|path| path.join("web-app-origins.json")),
            origins: Arc::default(),
        }
    }

    pub(super) async fn open(&self, id: AppId, files: AppFiles) -> Result<WebApp> {
        let mut origins = self.origins.lock().await;
        if let Some(origin) = origins.get(&id) {
            return Ok(WebApp::mount(origin.clone(), files));
        }
        let registry = self.registry.clone();
        let key = serde_json::to_string(&id)?;
        let (listener, store) =
            tokio::task::spawn_blocking(move || bind_origin(registry.as_deref(), &key)).await??;
        let origin = Arc::new(PreviewOrigin::start(
            TcpListener::from_std(listener)?,
            store,
        )?);
        origins.insert(id, origin.clone());
        Ok(WebApp::mount(origin, files))
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct SavedOrigin {
    port: u16,
    store: Uuid,
}

fn bind_origin(
    registry: Option<&Path>,
    key: &str,
) -> Result<(std::net::TcpListener, Option<Uuid>)> {
    let bind = |port| -> io::Result<_> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        Ok(listener)
    };
    let Some(registry) = registry else {
        return Ok((bind(0)?, None));
    };
    let directory = registry
        .parent()
        .context("Missing web app settings directory")?;
    fs::create_dir_all(directory)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(registry.with_extension("lock"))?;
    lock.lock()?;
    let mut saved: BTreeMap<String, SavedOrigin> = match fs::read(registry) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("Read saved web app origins")?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    if let Some(origin) = saved.get(key) {
        ensure!(origin.port != 0, "Invalid saved web app port");
        let listener = bind(origin.port).with_context(|| {
            format!("Web app port {} is unavailable. Close the process using that port and reopen the preview to access its saved data", origin.port)
        })?;
        return Ok((listener, Some(origin.store)));
    }

    for _ in 0..32 {
        let listener = bind(0)?;
        let port = listener.local_addr()?.port();
        if saved.values().any(|origin| origin.port == port) {
            continue;
        }
        let store = Uuid::new_v4();
        saved.insert(key.to_owned(), SavedOrigin { port, store });
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file_mut(), &saved)?;
        file.as_file().sync_all()?;
        file.persist(registry)?;
        return Ok((listener, Some(store)));
    }
    anyhow::bail!("Could not allocate a web app address")
}

type MountedFiles = Arc<RwLock<AppFiles>>;

#[derive(Clone)]
struct Site {
    host: String,
    routes: Arc<RwLock<HashMap<Uuid, MountedFiles>>>,
}

struct PreviewOrigin {
    site: Site,
    #[cfg(any(target_os = "macos", test))]
    store: Option<Uuid>,
    _close: oneshot::Sender<()>,
}

pub(super) struct WebApp {
    entry: String,
    origin: Arc<PreviewOrigin>,
    route: Uuid,
    files: MountedFiles,
}

impl std::fmt::Debug for WebApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebApp").finish_non_exhaustive()
    }
}

impl PreviewOrigin {
    fn start(listener: TcpListener, _store: Option<Uuid>) -> Result<Self> {
        let site = Site {
            host: listener.local_addr()?.to_string(),
            routes: Arc::default(),
        };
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
            site,
            #[cfg(any(target_os = "macos", test))]
            store: _store,
            _close: close,
        })
    }
}

impl WebApp {
    fn mount(origin: Arc<PreviewOrigin>, files: AppFiles) -> Self {
        let route = Uuid::new_v4();
        let files = Arc::new(RwLock::new(files));
        origin
            .site
            .routes
            .write()
            .expect("preview route lock is poisoned")
            .insert(route, files.clone());
        let entry = format!("http://{}/{route}/", origin.site.host);
        Self {
            entry,
            origin,
            route,
            files,
        }
    }

    pub(super) fn url(&self) -> &str {
        &self.entry
    }

    pub(super) fn replace(&self, files: AppFiles) {
        *self.files.write().expect("preview file lock is poisoned") = files;
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn data_store(&self) -> Option<Uuid> {
        self.origin.store
    }
}

impl Drop for WebApp {
    fn drop(&mut self) {
        self.origin
            .site
            .routes
            .write()
            .expect("preview route lock is poisoned")
            .remove(&self.route);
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
    let Some((route, path)) = request
        .uri()
        .path()
        .strip_prefix('/')
        .and_then(|p| p.split_once('/'))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(route) = Uuid::parse_str(route) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(files) = site
        .routes
        .read()
        .expect("preview route lock is poisoned")
        .get(&route)
        .cloned()
    else {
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
    let files = files.read().expect("preview file lock is poisoned");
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

    fn id(chat: Uuid, target: AppTarget) -> AppId {
        AppId {
            server: crate::profiles::LOCAL.to_owned(),
            chat,
            target,
        }
    }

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
        let dir = tempfile::tempdir()?;
        let previews = AppPreviews::new(Some(dir.path()));
        let chat = Uuid::new_v4();
        let draft = previews
            .open(
                id(
                    chat,
                    AppTarget::Draft {
                        agent: 1,
                        id: "draft".into(),
                    },
                ),
                snapshot("first")?,
            )
            .await?;
        let published = previews
            .open(id(chat, AppTarget::Artifact(1)), snapshot("first")?)
            .await?;
        let revision = previews
            .open(
                id(chat, AppTarget::Artifact(1)),
                snapshot("other revision")?,
            )
            .await?;
        assert_ne!(draft.origin.site.host, published.origin.site.host);
        assert_ne!(draft.data_store(), published.data_store());
        assert_eq!(published.origin.site.host, revision.origin.site.host);
        assert_eq!(published.data_store(), revision.data_store());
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
        assert_eq!(
            client
                .get(format!("{}assets/app.mjs", revision.url()))
                .send()
                .await?
                .text()
                .await?,
            "other revision"
        );
        for url in [
            format!("{}source/App.svelte", draft.url()),
            format!("http://{}/index.html", draft.origin.site.host),
        ] {
            assert_eq!(
                client.get(url).send().await?.status(),
                StatusCode::NOT_FOUND
            );
        }
        Ok(())
    }

    #[test]
    fn saved_app_origin_survives_restart_without_remapping_an_occupied_port() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("web-app-origins.json");
        let chat = Uuid::new_v4();
        let app = serde_json::to_string(&id(chat, AppTarget::Artifact(1)))?;
        let (first, store) = bind_origin(Some(&file), &app)?;
        let address = first.local_addr()?;
        assert!(store.is_some());
        assert!(bind_origin(Some(&file), &app).is_err());
        drop(first);

        let (reopened, reopened_store) = bind_origin(Some(&file), &app)?;
        assert_eq!(address, reopened.local_addr()?);
        assert_eq!(store, reopened_store);
        let other = serde_json::to_string(&id(Uuid::new_v4(), AppTarget::Artifact(1)))?;
        let (other_socket, other_store) = bind_origin(Some(&file), &other)?;
        assert_ne!(address, other_socket.local_addr()?);
        assert_ne!(store, other_store);
        Ok(())
    }
}
