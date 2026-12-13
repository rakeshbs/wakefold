//! Load pin previews through the same isolated preview paths used in chats.

use super::pins::{Origin, Source};
use crate::{
    connection::{ArtifactRevision, Daemon},
    servers::{
        artifacts::{HtmlMode, Preview, preview_revision},
        dashboard::{draft_document, draft_files},
        html::HtmlDocument,
        web_app::{AppId, AppPreviews, AppTarget},
    },
};
use anyhow::{Context, Result, ensure};
use gpui::{Image, ImageFormat};
use std::{
    cmp::Reverse,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::AsyncReadExt;

pub(super) enum Body {
    Ready(Preview),
    Pdf(tempfile::TempDir, PathBuf),
}

pub(super) struct Published {
    pub(super) current: ArtifactRevision,
    pub(super) revisions: Vec<u64>,
}

pub(super) async fn remote(
    client: Daemon,
    source: Source,
    previews: AppPreviews,
) -> Result<(Body, Option<Published>)> {
    match source {
        Source::Artifact {
            origin,
            artifact,
            revision,
            ..
        } => {
            let mut files: Vec<_> = client
                .artifact_revisions(origin.chat)
                .await?
                .into_iter()
                .filter(|file| file.artifact_id == artifact)
                .collect();
            files.sort_unstable_by_key(|file| Reverse(file.revision));
            let file = files
                .iter()
                .find(|file| revision.is_none_or(|revision| file.revision == revision))
                .context("This artifact revision is unavailable")?;
            let body = published_body(&client, &origin, file, &previews).await?;
            Ok((
                body,
                Some(Published {
                    current: file.clone(),
                    revisions: files.iter().map(|file| file.revision).collect(),
                }),
            ))
        }
        Source::Draft {
            origin,
            agent,
            dashboard,
        } => {
            let draft = client
                .dashboard_drafts(origin.chat)
                .await?
                .into_iter()
                .find(|draft| draft.agent_id == agent && draft.dashboard_id == dashboard)
                .context("This draft is unavailable")?;
            let document = if draft.web_app {
                let files = draft_files(&client, origin.chat, &draft).await?;
                let app = previews
                    .open(
                        AppId {
                            server: origin.server,
                            chat: origin.chat,
                            target: AppTarget::Draft {
                                agent,
                                id: dashboard,
                            },
                        },
                        files,
                    )
                    .await?;
                Arc::new(HtmlDocument::web_app(Arc::new(app)))
            } else {
                draft_document(&client.dashboard_draft(origin.chat, &draft).await?)
            };
            Ok((Body::Ready(Preview::Html(document, HtmlMode::Page)), None))
        }
        Source::File { path } => Ok((local(path).await?, None)),
    }
}

async fn published_body(
    client: &Daemon,
    origin: &Origin,
    file: &ArtifactRevision,
    previews: &AppPreviews,
) -> Result<Body> {
    if extension(Path::new(&file.filename)) == "pdf" {
        if file.size_bytes > 64 * 1024 * 1024 {
            return Ok(Body::Ready(Preview::Notice(
                "This PDF is too large for an inline preview.".into(),
            )));
        }
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("preview.pdf");
        client.download_revision(origin.chat, file, &path).await?;
        return Ok(Body::Pdf(directory, path));
    }
    Ok(Body::Ready(
        preview_revision(client, origin.chat, file, previews, origin.server.clone()).await?,
    ))
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) async fn local(path: PathBuf) -> Result<Body> {
    let file = tokio::fs::File::open(&path)
        .await
        .context("This file is unavailable. Use Locate file to update its pin")?;
    let metadata = file.metadata().await?;
    ensure!(metadata.is_file(), "Choose a file to preview");
    let ext = extension(&path);
    if ext == "pdf" && metadata.len() <= 64 * 1024 * 1024 {
        return Ok(Body::Pdf(tempfile::tempdir()?, path));
    }
    let format = match ext.as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        _ => None,
    };
    let preview = if let Some(format) = format {
        const IMAGE_LIMIT: u64 = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        file.take(IMAGE_LIMIT + 1).read_to_end(&mut bytes).await?;
        ensure!(
            bytes.len() as u64 <= IMAGE_LIMIT,
            "This image is too large for an inline preview"
        );
        Preview::Image(Image::from_bytes(format, bytes).into(), None)
    } else if matches!(
        ext.as_str(),
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "log"
    ) {
        let mut bytes = Vec::new();
        file.take(4096).read_to_end(&mut bytes).await?;
        Preview::Text {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            markdown: false,
        }
    } else {
        Preview::Notice("Open this file in its default app.".into())
    };
    Ok(Body::Ready(preview))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{connection::tests::http_fixture, servers::web_app};
    use axum::{Router, http::header, routing::get};
    use serde_json::json;
    use std::io::{Cursor, Write};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn pinned_app_uses_the_workspace_origin_and_data_store_for_each_revision() -> Result<()> {
        let mut bundle = zip::ZipWriter::new(Cursor::new(Vec::new()));
        bundle.start_file("index.html", zip::write::SimpleFileOptions::default())?;
        bundle.write_all(b"<h1>Task Tracker</h1><button>Add task</button>")?;
        let bytes = bundle.finish()?.into_inner();
        let revisions = json!([1, 2].map(|revision| json!({
            "artifact_id": 7, "revision": revision, "run_id": 2, "title": "Task Tracker",
            "filename": web_app::FILENAME, "size_bytes": bytes.len()
        })))
        .to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let router =
            Router::new()
                .route(
                    "/chats/{chat}/artifact-revisions",
                    get(move || async move {
                        ([(header::CONTENT_TYPE, "application/json")], revisions)
                    }),
                )
                .route(
                    "/artifacts/{id}/revisions/{revision}",
                    get(move || async move { bytes }),
                );
        let service = tokio::spawn(async move { axum::serve(listener, router).await });
        let client = http_fixture(address)?;
        let directory = tempfile::tempdir()?;
        let previews = AppPreviews::new(Some(directory.path()));
        let origin = Origin {
            server: format!("http://{address}/"),
            chat: uuid::Uuid::new_v4(),
            label: "Task Tracker · Test server".into(),
        };
        let source = |revision| Source::Artifact {
            origin: origin.clone(),
            artifact: 7,
            filename: web_app::FILENAME.into(),
            revision,
        };
        let (latest, published) = remote(client.clone(), source(None), previews.clone()).await?;
        let (exact, prior) = remote(client.clone(), source(Some(1)), previews.clone()).await?;
        let published = published.unwrap();
        assert_eq!(published.current.revision, 2);
        assert_eq!(published.revisions, vec![2, 1]);
        assert_eq!(prior.unwrap().current.revision, 1);
        let workspace = preview_revision(
            &client,
            origin.chat,
            &published.current,
            &previews,
            origin.server,
        )
        .await?;
        let Body::Ready(Preview::Html(latest, _)) = latest else {
            panic!("Expected app preview")
        };
        let Body::Ready(Preview::Html(exact, _)) = exact else {
            panic!("Expected app preview")
        };
        let Preview::Html(workspace, _) = workspace else {
            panic!("Expected app preview")
        };
        let workspace = workspace.app.as_ref().unwrap();
        assert!(workspace.data_store().is_some());
        for document in [latest, exact] {
            let app = document.app.as_ref().unwrap();
            assert_eq!(app.data_store(), workspace.data_store());
            assert_eq!(
                reqwest::Url::parse(app.url())?.origin(),
                reqwest::Url::parse(workspace.url())?.origin()
            );
        }
        service.abort();
        Ok(())
    }
}
