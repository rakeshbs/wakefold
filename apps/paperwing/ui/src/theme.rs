//! Desktop appearance is shared by all windows. The daemon has no theme preference.
use gpui::{App, Global};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
};

pub(crate) const IRIS: u32 = 0xb2a2eb;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Theme {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub text: u32,
    pub muted: u32,
    pub secondary: u32,
    pub accent: u32,
    pub border: u32,
    pub tint: u32,
    pub conversation_surface: u32,
    pub artifact: u32,
    pub icon_coral: u32,
    pub icon_blue: u32,
    pub artifact_surface: u32,
    pub artifact_border: u32,
    pub background: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub warning: u32,
    pub on_accent: u32,
    pub accent_hover: u32,
    pub warning_border: u32,
    pub warning_surface: u32,
    pub scroll_thumb: u32,
    pub selection: u32,
}
impl Theme {
    pub fn palette(self) -> Palette {
        match self {
            Self::Light => Palette {
                text: 0x23382f,
                muted: 0x596b62,
                secondary: 0x65766e,
                accent: 0x285d48,
                border: 0xdce3dc,
                tint: 0xe6eee6,
                conversation_surface: 0xe6eee6,
                artifact: 0x604c8b,
                icon_coral: 0xaa493f,
                icon_blue: 0x315a94,
                artifact_surface: 0xf3eff9,
                artifact_border: 0xd2c6e3,
                background: 0xfdfdfa,
                sidebar: 0xf3f5ef,
                surface: 0xffffff,
                warning: 0x876423,
                on_accent: 0xffffff,
                accent_hover: 0x36755b,
                warning_border: 0xe6d8b9,
                warning_surface: 0xfaf6ec,
                scroll_thumb: 0xa4b2a6,
                selection: 0x77a09355,
            },
            Self::Dark => Palette {
                text: 0xf3f3ec,
                muted: 0xc3ccc7,
                secondary: 0xadb7b3,
                accent: 0xa8dbc3,
                border: 0x3b4241,
                tint: 0x323b38,
                conversation_surface: 0x34403b,
                artifact: 0xc4a4df,
                icon_coral: 0xec8d7c,
                icon_blue: 0xaac9ff,
                artifact_surface: 0x282d2d,
                artifact_border: 0x53585b,
                background: 0x222627,
                sidebar: 0x1c1f20,
                surface: 0x282d2d,
                warning: 0xf0c674,
                on_accent: 0x192820,
                accent_hover: 0xace8c9,
                warning_border: 0x625442,
                warning_surface: 0x302d29,
                scroll_thumb: 0x77757b,
                selection: 0x43645eff,
            },
        }
    }
    fn other(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
    fn read(path: &Path) -> anyhow::Result<Self> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }
    fn save(self, path: &Path) -> anyhow::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("Invalid appearance settings path"))?;
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(tmp.as_file_mut(), &self)?;
        tmp.persist(path)?;
        Ok(())
    }
}

#[derive(Default)]
struct Appearance {
    theme: Rc<Cell<Theme>>,
    path: Option<PathBuf>,
}
impl Global for Appearance {}

pub(crate) fn initialize(cx: &mut App) {
    let path = crate::local_daemon::config_dir().map(|p| p.join("appearance.json"));
    let theme = path
        .as_deref()
        .map(Theme::read)
        .transpose()
        .unwrap_or_else(|e| {
            eprintln!("Could not load appearance settings: {e}");
            None
        })
        .unwrap_or_default();
    cx.set_global(Appearance {
        theme: Rc::new(Cell::new(theme)),
        path,
    });
    apply_scrollbar_theme(cx);
}
pub(crate) fn current(cx: &App) -> Theme {
    cx.try_global::<Appearance>()
        .map(|a| a.theme.get())
        .unwrap_or_default()
}
pub(crate) fn palette(cx: &App) -> Palette {
    current(cx).palette()
}

/// Open PDF tabs read the same appearance setting whenever they repaint.
pub(crate) fn pdf_style(cx: &mut App) -> gpui_pdf::PdfStyleFn {
    let theme = Rc::clone(&cx.default_global::<Appearance>().theme);
    Rc::new(move || {
        let colors = theme.get().palette();
        gpui_pdf::PdfStyle {
            bg: gpui::rgb(colors.sidebar).into(),
            border: gpui::rgb(colors.border).into(),
            placeholder_bg: gpui::rgb(colors.artifact_surface).into(),
            placeholder_fg: gpui::rgb(colors.muted).into(),
            header_fg: gpui::rgb(colors.text).into(),
            header_muted: gpui::rgb(colors.muted).into(),
        }
    })
}

/// The standalone scrollbar reads its colors from GPUI Component's app-wide theme.
pub(crate) fn ensure_scrollbar_theme(cx: &mut App) {
    if !cx.has_global::<gpui::component::Theme>() {
        apply_scrollbar_theme(cx);
    }
}

fn apply_scrollbar_theme(cx: &mut App) {
    use gpui::component::{Theme as ComponentTheme, ThemeMode, ThemeRegistry};
    if !cx.has_global::<ThemeRegistry>() {
        gpui::init(cx);
    }
    let appearance = current(cx);
    let mode = match appearance {
        Theme::Dark => ThemeMode::Dark,
        Theme::Light => ThemeMode::Light,
    };
    ComponentTheme::change(mode, None, cx);
    let colors = appearance.palette();
    ComponentTheme::update(cx, |theme| {
        theme.scrollbar_mode = gpui::component::scroll::ScrollbarMode::Always;
        theme.scrollbar = gpui::Hsla::transparent_black();
        theme.scrollbar_thumb = gpui::rgb(colors.scroll_thumb).into();
        theme.scrollbar_thumb_hover = gpui::rgb(colors.muted).into();
        theme.border = gpui::rgb(colors.border).into();
    });
}

pub(crate) fn toggle_button(expanded: bool, cx: &App) -> gpui::Stateful<gpui::Div> {
    use crate::{
        icons::Icon,
        style::{ROW_INSET, height, hit, label, sidebar_icon, space, text},
    };
    use gpui::{prelude::*, px};
    let colors = palette(cx);
    let (icon, ink, title) = match current(cx) {
        Theme::Dark => (Icon::Sun, colors.warning, "Light mode"),
        Theme::Light => (Icon::Moon, colors.artifact, "Dark mode"),
    };
    let button = hit("toggle-theme")
        .flex_none()
        .h(px(height::ROW))
        .child(sidebar_icon(icon, ink));
    let button = if expanded {
        button
            .px(px(ROW_INSET))
            .gap(px(space::ICON_GAP))
            .child(label(title, text::UI, colors.text))
    } else {
        button.w(px(height::ROW)).justify_center()
    };
    button.on_click(|_, _, cx| {
        let theme = current(cx).other();
        let settings = cx.default_global::<Appearance>();
        settings.theme.set(theme);
        if let Some(path) = &settings.path
            && let Err(error) = theme.save(path)
        {
            eprintln!("Could not save appearance settings: {error}");
        }
        apply_scrollbar_theme(cx);
        cx.refresh_windows();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_is_dark_and_user_choice_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appearance.json");
        assert_eq!(Theme::read(&path).unwrap(), Theme::Dark);
        for theme in [Theme::Light, Theme::Dark] {
            theme.save(&path).unwrap();
            assert_eq!(Theme::read(&path).unwrap(), theme);
        }
    }
}
