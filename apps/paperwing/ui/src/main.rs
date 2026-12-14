//! Paperwing, the native desktop client for a local or remote Wakefold daemon.
extern crate gpui_kit as gpui;

mod brand;
mod connection;
mod icons;
mod input;
mod local_daemon;
mod markdown;
mod motion;
mod nori;
mod preview;
mod profiles;
mod reply_export;
mod servers;
mod style;
mod theme;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, actions, prelude::*, px,
    size,
};

actions!(workspace, [SendMessage, Quit]);

fn main() -> anyhow::Result<()> {
    let preview = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "--preview" => true,
        [arg] if arg == "--version" || arg == "-V" => {
            println!("{} {}", brand::NAME, env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [arg] if arg == "--help" || arg == "-h" => {
            println!("Usage: wakefold-desktop [--preview | --version]");
            return Ok(());
        }
        _ => anyhow::bail!("Usage: wakefold-desktop [--preview]"),
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let app = gpui::application().with_assets(gpui::assets::Assets);
    app.run(move |cx: &mut App| {
        cx.set_app_identity("app.wakefold.desktop.dev", brand::NAME);
        theme::initialize(cx);
        input::bind(cx);
        cx.bind_keys([
            KeyBinding::new("enter", SendMessage, Some("TextInput")),
            KeyBinding::new("cmd-q", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        #[cfg(target_os = "macos")]
        {
            brand::set_dock_icon();
            cx.set_menus([gpui::Menu::new(brand::NAME).items([gpui::MenuItem::action(
                format!("Quit {}", brand::NAME),
                Quit,
            )])]);
        }

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1180.), px(745.)), cx);
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(
                    if preview {
                        format!("{} Design Preview", brand::NAME)
                    } else {
                        brand::NAME.to_owned()
                    }
                    .into(),
                ),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(px(850.), px(560.))),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        if preview {
            gpui::open_window(options, cx, |_, cx| cx.new(preview::Desktop::new))
                .expect("open desktop preview");
        } else {
            gpui::open_window(options, cx, move |_, cx| {
                cx.new(|cx| servers::Servers::new(runtime, cx))
            })
            .expect("open desktop");
        }
        cx.activate(true);
    });
    Ok(())
}
