//! Read only selected regular files. The daemon sees basenames and bytes on Send.
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::watch;
use uuid::Uuid;
use wakefold_chat_ui::{AttachmentLimits, UPLOAD_CHUNK, UploadFile};

use super::Daemon;

#[derive(Clone, Debug)]
pub(crate) struct LocalFile {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    modified: Option<SystemTime>,
}

impl LocalFile {
    pub fn select(path: PathBuf) -> Result<Self> {
        let metadata = path
            .symlink_metadata()
            .context("Could not inspect the selected file.")?;
        ensure!(
            metadata.is_file(),
            "Choose regular files, without folders or symlinks."
        );
        let name = path
            .file_name()
            .context("Missing filename.")?
            .to_string_lossy()
            .replace('\\', "_");
        Ok(Self {
            path,
            name,
            size_bytes: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    async fn open(&self) -> Result<tokio::fs::File> {
        let metadata = tokio::fs::symlink_metadata(&self.path)
            .await
            .with_context(|| format!("Cannot read {}. Remove it or choose it again.", self.name))?;
        ensure!(
            metadata.is_file()
                && self.size_bytes == metadata.len()
                && self.modified == metadata.modified().ok(),
            "{} changed. Remove it and attach the current file as a new request.",
            self.name
        );
        tokio::fs::File::open(&self.path)
            .await
            .with_context(|| format!("Could not open {}.", self.name))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Progress {
    Checking(u64),
    Uploading(u64),
}

impl Daemon {
    pub(crate) async fn upload(
        &self,
        chat: Uuid,
        key: Uuid,
        files: Vec<LocalFile>,
        progress: watch::Sender<Progress>,
    ) -> Result<Vec<UploadFile>> {
        self.upload_to(format!("chats/{chat}/uploads/{key}"), files, progress)
            .await
    }
    pub(crate) async fn upload_project_file(
        &self,
        project: Uuid,
        folder: String,
        replace: Option<Uuid>,
        file: LocalFile,
    ) -> Result<()> {
        let key = Uuid::new_v4();
        let (progress, _) = watch::channel(Progress::Checking(0));
        self.upload_to(
            format!("projects/{project}/uploads/{key}"),
            vec![file],
            progress,
        )
        .await?;
        self.post(
            self.url.join(&format!("projects/{project}/library"))?,
            serde_json::json!({"key":key,"folder":folder,"replace":replace}),
        )
        .await?;
        Ok(())
    }

    async fn upload_to(
        &self,
        path: String,
        files: Vec<LocalFile>,
        progress: watch::Sender<Progress>,
    ) -> Result<Vec<UploadFile>> {
        let limits = self.get::<AttachmentLimits>("uploads").await.context(
            "Could not get attachment limits. Check your connection and daemon version.",
        )?;
        limits
            .check(files.iter().map(|file| file.size_bytes))
            .map_err(|message| {
                anyhow::anyhow!(
                    "{message} Limits are {} files, {} bytes each, {} bytes total.",
                    limits.max_files,
                    limits.max_file_bytes,
                    limits.max_message_bytes
                )
            })?;

        let mut manifest = Vec::with_capacity(files.len());
        let mut checked = 0;
        let mut buffer = vec![0; UPLOAD_CHUNK];
        for file in &files {
            let mut input = file.open().await?.take(file.size_bytes);
            let mut hash = Sha256::new();
            while input.limit() > 0 {
                let n = input.read(&mut buffer).await?;
                ensure!(
                    n > 0,
                    "{} changed while reading. Attach it again.",
                    file.name
                );
                hash.update(&buffer[..n]);
                checked += n as u64;
                progress.send_replace(Progress::Checking(checked));
            }
            manifest.push(UploadFile {
                name: file.name.clone(),
                size_bytes: file.size_bytes,
                sha256: format!("{:x}", hash.finalize()),
            });
        }

        let offsets: Vec<u64> = self
            .post(self.url.join(&path)?, serde_json::to_value(&manifest)?)
            .await?
            .json()
            .await?;
        ensure!(
            offsets.len() == files.len()
                && offsets.iter().zip(&files).all(|(&n, f)| n <= f.size_bytes),
            "Invalid upload offsets from the daemon."
        );
        let mut sent = offsets.iter().sum();
        progress.send_replace(Progress::Uploading(sent));
        for (index, (file, mut offset)) in files.iter().zip(offsets).enumerate() {
            let mut input = file.open().await?;
            input.seek(std::io::SeekFrom::Start(offset)).await?;
            while offset < file.size_bytes {
                let len = (file.size_bytes - offset).min(UPLOAD_CHUNK as u64) as usize;
                let mut chunk = vec![0; len];
                input.read_exact(&mut chunk).await?;
                let url = self.url.join(&format!("{path}/{index}?offset={offset}"))?;
                self.mutate(
                    self.http
                        .put(url)
                        .timeout(Duration::from_secs(60))
                        .header("content-type", "application/octet-stream")
                        .body(chunk),
                )
                .await?;
                offset += len as u64;
                sent += len as u64;
                progress.send_replace(Progress::Uploading(sent));
            }
        }
        Ok(manifest)
    }

    pub(crate) async fn cancel_upload(&self, chat: Uuid, key: Uuid) -> Result<()> {
        let url = self.url.join(&format!("chats/{chat}/uploads/{key}"))?;
        self.mutate(self.http.delete(url)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::Query;
    use axum::http::StatusCode;
    use axum::routing::{get, post, put};
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn retry_resumes_after_a_lost_chunk_acknowledgement() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = crate::connection::tests::http_fixture(listener.local_addr()?)?;
        let chat = Uuid::new_v4();
        let request = Uuid::new_v4();
        let url = format!("/chats/{chat}/uploads/{request}");
        let uploaded = Arc::new(Mutex::new(Vec::new()));
        let offsets = uploaded.clone();
        let sink = uploaded.clone();
        let files = tempfile::tempdir()?;
        let path = files.path().join("raw");
        let mut data = vec![0xff; UPLOAD_CHUNK + 13];
        data[UPLOAD_CHUNK] = 0;
        std::fs::write(&path, &data)?;
        let selected = LocalFile::select(path.clone())?;
        let router = Router::new()
            .route(
                "/uploads",
                get(|| async { Json(AttachmentLimits::default()) }),
            )
            .route(
                &url,
                post(move |Json(manifest): Json<Vec<UploadFile>>| {
                    let len = offsets.lock().unwrap().len();
                    async move {
                        assert_eq!(manifest[0].name, "raw");
                        Json([len])
                    }
                }),
            )
            .route(
                &format!("{url}/0"),
                put(
                    move |Query(q): Query<std::collections::HashMap<String, usize>>,
                          bytes: Bytes| {
                        let sink = sink.clone();
                        async move {
                            let mut sink = sink.lock().unwrap();
                            assert_eq!(q["offset"], sink.len());
                            assert!(bytes.len() <= UPLOAD_CHUNK);
                            sink.extend_from_slice(&bytes);
                            if q["offset"] == 0 {
                                StatusCode::SERVICE_UNAVAILABLE
                            } else {
                                StatusCode::NO_CONTENT
                            }
                        }
                    },
                ),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (progress, rx) = watch::channel(Progress::Checking(0));
        assert!(
            client
                .upload(chat, request, vec![selected.clone()], progress.clone())
                .await
                .is_err()
        );
        assert_eq!(uploaded.lock().unwrap().len(), UPLOAD_CHUNK);
        let manifest = client
            .upload(chat, request, vec![selected.clone()], progress.clone())
            .await?;
        assert_eq!(manifest[0].sha256, format!("{:x}", Sha256::digest(&data)));
        assert!(matches!(*rx.borrow(), Progress::Uploading(n) if n == data.len() as u64));
        assert_eq!(*uploaded.lock().unwrap(), data);
        std::fs::write(&path, b"different")?;
        let error = client
            .upload(chat, request, vec![selected], progress)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("changed"));
        assert!(LocalFile::select(files.path().into()).is_err());
        server.abort();
        Ok(())
    }
}
