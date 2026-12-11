//! Read-only samples for the pin grid. Interactive content stays in the single
//! full preview, so scrolling Home never launches a web app for every pin.
use super::{Servers, Source};
use crate::connection::Daemon;
use anyhow::{Context as _, Result, ensure};
use gpui::{Context, RenderImage, SharedString, Task};
use std::{io::Cursor, path::Path, sync::Arc};
use tokio::io::AsyncReadExt;

const CONCURRENCY: usize = 3;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const EDGE: u32 = 640;

pub(super) enum TilePreview {
    Loading { _task: Task<()> },
    Text(SharedString),
    Image(Arc<RenderImage>),
    Unavailable,
}

enum Kind {
    Text,
    Image,
    Pdf,
}

fn kind(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "md" | "markdown" | "txt" | "json" | "csv" | "tsv" | "log" | "toml" | "yaml" | "yml"
        | "rs" | "py" | "js" | "css" | "xml" => Some(Kind::Text),
        "png" | "jpg" | "jpeg" | "gif" | "webp" => Some(Kind::Image),
        "pdf" => Some(Kind::Pdf),
        _ => None,
    }
}

pub(super) fn supported(source: &Source) -> bool {
    match source {
        Source::File { path } => kind(path).is_some(),
        Source::Artifact { filename, .. } => kind(Path::new(filename)).is_some(),
        Source::Draft { .. } => false,
    }
}

impl Servers {
    pub(super) fn load_thumbnails(&mut self, cx: &mut Context<Self>) {
        let mut loading = self
            .home
            .thumbnails
            .values()
            .filter(|tile| matches!(tile, TilePreview::Loading { .. }))
            .count();
        for pin in &self.home.pins {
            if loading >= CONCURRENCY {
                break;
            }
            let id = pin.id;
            if self.home.thumbnails.contains_key(&id)
                || !supported(&pin.source)
                || self
                    .home
                    .preview
                    .as_ref()
                    .is_some_and(|active| active.pin == id)
            {
                continue;
            }
            let source = pin.source.clone();
            let server = source.origin().map(|origin| origin.server.as_str());
            let profile = server.and_then(|url| self.profile_for_pin(url));
            let connected = self
                .client
                .clone()
                .filter(|_| server == Some(self.active.url.as_str()));
            let runtime = self.runtime.handle().clone();
            let task = cx.spawn(async move |view, cx| {
                let result = async {
                    let client = if source.origin().is_some() {
                        Some(Self::pin_client(connected, profile, cx).await?)
                    } else {
                        None
                    };
                    runtime.spawn(load(source, client)).await?
                }
                .await;
                let _ = view.update(cx, |s, cx| {
                    if let Some(slot) = s.home.thumbnails.get_mut(&id) {
                        *slot = result.unwrap_or(TilePreview::Unavailable);
                        cx.notify();
                    }
                });
            });
            self.home
                .thumbnails
                .insert(id, TilePreview::Loading { _task: task });
            loading += 1;
        }
    }
}

async fn load(source: Source, client: Option<Daemon>) -> Result<TilePreview> {
    match source {
        Source::File { path } => sample(&path, &path).await,
        Source::Artifact {
            origin,
            artifact,
            revision,
            ..
        } => {
            let client = client.context("Missing source server")?;
            let file = client
                .artifact_revisions(origin.chat)
                .await?
                .into_iter()
                .filter(|file| {
                    file.artifact_id == artifact && revision.is_none_or(|r| file.revision == r)
                })
                .max_by_key(|file| file.revision)
                .context("Missing revision")?;
            let name = Path::new(&file.filename);
            ensure!(
                file.size_bytes <= MAX_BYTES && kind(name).is_some(),
                "No static preview"
            );
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("sample");
            client.download_revision(origin.chat, &file, &path).await?;
            sample(&path, name).await
        }
        Source::Draft { .. } => Ok(TilePreview::Unavailable),
    }
}

async fn sample(path: &Path, name: &Path) -> Result<TilePreview> {
    let kind = kind(name).context("Unknown file type")?;
    ensure!(
        tokio::fs::metadata(path).await?.is_file(),
        "Expected a regular file"
    );
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    if matches!(kind, Kind::Text) {
        file.take(4096).read_to_end(&mut bytes).await?;
        let excerpt = String::from_utf8_lossy(&bytes)
            .split_whitespace()
            .take(65)
            .collect::<Vec<_>>()
            .join(" ");
        ensure!(!excerpt.is_empty() && !excerpt.contains('\0'), "No text");
        return Ok(TilePreview::Text(
            excerpt.chars().take(360).collect::<String>().into(),
        ));
    }
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).await?;
    ensure!(bytes.len() as u64 <= MAX_BYTES, "Preview too large");
    tokio::task::spawn_blocking(move || {
        if matches!(kind, Kind::Pdf) {
            let doc =
                gpui_pdf::parse(Arc::new(bytes)).map_err(|_| anyhow::anyhow!("Cannot read PDF"))?;
            let (w, h) = *gpui_pdf::page_dims(&doc).first().context("Empty PDF")?;
            ensure!(
                w > 0. && h > 0. && w.is_finite() && h.is_finite(),
                "Invalid page"
            );
            let page = gpui_pdf::render_page(&doc, 0, EDGE as f32 / w.max(h))
                .map_err(anyhow::Error::msg)?;
            return Ok(TilePreview::Image(page));
        }
        let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let mut rgba = reader.decode()?.thumbnail(EDGE, EDGE).into_rgba8();
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Ok(TilePreview::Image(Arc::new(RenderImage::new(vec![
            image::Frame::new(rgba),
        ]))))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn excerpts_and_images_come_from_the_pinned_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("notes.md");
        std::fs::write(&path, format!("North\n  branch {}", "text ".repeat(3000)))?;
        let TilePreview::Text(excerpt) = sample(&path, &path).await? else {
            panic!("missing text")
        };
        assert!(excerpt.starts_with("North branch text") && excerpt.len() <= 360);
        let image = dir.path().join("photo.PNG");
        image::RgbaImage::new(1000, 300).save(&image)?;
        let TilePreview::Image(frame) = sample(&image, &image).await? else {
            panic!("missing image")
        };
        assert_eq!(frame.size(0).width.0, 640);
        assert!(kind(Path::new("interactive.wakefold.zip")).is_none());
        let pdf = dir.path().join("one.pdf");
        std::fs::write(
            &pdf,
            b"%PDF-1.4
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 320 480] /Resources << >> >> endobj
trailer << /Root 1 0 R /Size 4 >>
%%EOF",
        )?;
        let TilePreview::Image(page) = sample(&pdf, &pdf).await? else {
            panic!("missing PDF page")
        };
        assert_eq!(page.size(0).height.0, 640);
        Ok(())
    }
}
