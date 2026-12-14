//! Saved pins and their placement on Home.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    pub(super) const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Large];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
        }
    }

    fn columns(self) -> usize {
        match self {
            Self::Small => 1,
            Self::Medium => 2,
            Self::Large => 3,
        }
    }

    fn height(self) -> f32 {
        match self {
            Self::Small => 84.,
            Self::Medium => 232.,
            Self::Large => 420.,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Origin {
    pub(super) server: String,
    pub(super) chat: Uuid,
    pub(super) label: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Source {
    File {
        path: PathBuf,
    },
    Artifact {
        origin: Origin,
        artifact: i64,
        filename: String,
        revision: Option<u64>,
    },
    Draft {
        origin: Origin,
        agent: i64,
        dashboard: String,
    },
}

impl Source {
    pub(super) fn origin(&self) -> Option<&Origin> {
        match self {
            Self::Artifact { origin, .. } | Self::Draft { origin, .. } => Some(origin),
            Self::File { .. } => None,
        }
    }

    pub(super) fn same_item(&self, other: &Self) -> bool {
        let same_chat = |a: &Origin, b: &Origin| a.server == b.server && a.chat == b.chat;
        match (self, other) {
            (Self::File { path: a }, Self::File { path: b }) => a == b,
            (
                Self::Artifact {
                    origin: a,
                    artifact: x,
                    ..
                },
                Self::Artifact {
                    origin: b,
                    artifact: y,
                    ..
                },
            ) => same_chat(a, b) && x == y,
            (
                Self::Draft {
                    origin: a,
                    agent: x,
                    dashboard: first,
                },
                Self::Draft {
                    origin: b,
                    agent: y,
                    dashboard: second,
                },
            ) => same_chat(a, b) && x == y && first == second,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Pin {
    pub(super) id: Uuid,
    pub(super) title: String,
    pub(super) size: Size,
    pub(super) source: Source,
}

impl Pin {
    pub(super) fn file(path: PathBuf) -> Self {
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            id: Uuid::new_v4(),
            title,
            size: Size::Small,
            source: Source::File { path },
        }
    }
}

pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("Read saved pins"),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn edit<T: DeserializeOwned + Serialize>(
    path: &Path,
    edit: impl FnOnce(&mut Vec<T>) -> Result<()>,
) -> Result<Vec<T>> {
    let parent = path.parent().context("Missing Home settings directory")?;
    fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.try_lock()
        .context("Another Paperwing window is saving pins")?;
    let mut pins = read(path)?;
    edit(&mut pins)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(file.as_file_mut(), &pins)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(pins)
}

pub(super) fn reorder(pins: &mut [Pin], id: Uuid, target: Uuid) {
    let Some(from) = pins.iter().position(|pin| pin.id == id) else {
        return;
    };
    let Some(to) = pins.iter().position(|pin| pin.id == target) else {
        return;
    };
    if from < to {
        pins[from..=to].rotate_left(1);
    } else if to < from {
        pins[to..=from].rotate_right(1);
    }
}

pub(super) const GAP: f32 = 12.;

pub(super) struct Tile {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

pub(super) fn layout(width: f32, sizes: impl IntoIterator<Item = (Size, f32)>) -> (Vec<Tile>, f32) {
    let columns = ((width + GAP) / (216. + GAP)).floor().clamp(1., 4.) as usize;
    let column_width = (width - (columns - 1) as f32 * GAP) / columns as f32;
    let mut heights = vec![0_f32; columns];
    let mut tiles = Vec::new();
    for (size, extra_height) in sizes {
        let span = size.columns().min(columns);
        let (start, y) = heights
            .windows(span)
            .map(|columns| columns.iter().copied().fold(0., f32::max))
            .enumerate()
            .min_by(|(_, left), (_, right)| left.total_cmp(right))
            .expect("at least one column fits");
        let height = size.height() + extra_height;
        heights[start..start + span].fill(y + height + GAP);
        tiles.push(Tile {
            x: start as f32 * (column_width + GAP),
            y,
            width: span as f32 * (column_width + GAP) - GAP,
            height,
        });
    }
    let bottom = (heights.into_iter().fold(0., f32::max) - GAP).max(0.);
    (tiles, bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_order_and_preserves_edits_from_another_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("home.json");
        let a = Pin::file(PathBuf::from("/tmp/notes.md"));
        let mut b = Pin::file(PathBuf::from("/tmp/survey.csv"));
        b.size = Size::Large;
        edit(&path, |pins| {
            pins.push(a.clone());
            Ok(())
        })
        .unwrap();
        edit(&path, |pins| {
            pins.push(b.clone());
            Ok(())
        })
        .unwrap();
        edit(&path, |pins| {
            reorder(pins, a.id, b.id);
            Ok(())
        })
        .unwrap();
        assert_eq!(read::<Pin>(&path).unwrap(), vec![b, a]);
    }

    #[test]
    fn small_tiles_stack_beside_a_large_tile_and_fit_narrow_windows() {
        let sizes = [(Size::Large, 0.), (Size::Small, 0.), (Size::Small, 0.)];
        let (wide, _) = layout(1000., sizes);
        assert_eq!(wide[1].y, 0.);
        assert_eq!(wide[1].x, wide[0].width + GAP);
        assert_eq!(wide[2].y, wide[1].height + GAP);
        let (narrow, bottom) = layout(250., sizes);
        assert!(narrow.iter().all(|tile| tile.width == 250. && tile.x == 0.));
        assert_eq!(bottom, narrow[2].y + narrow[2].height);
    }
}
