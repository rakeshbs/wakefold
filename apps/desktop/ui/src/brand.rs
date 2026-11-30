//! Paperwing's native name and sidebar wordmark.

use std::sync::{Arc, LazyLock};

use gpui::{App, Image, ImageFormat, IntoElement, Role, img, prelude::*, px};

use crate::theme::{self, Theme};

pub(crate) const NAME: &str = "Paperwing";

const WORDMARK: &str = include_str!("../assets/paperwing.svg");
const WORDMARK_WIDTH: f32 = 132.;
const WORDMARK_HEIGHT: f32 = WORDMARK_WIDTH * 110. / 493.;

static LIGHT_WORDMARK: LazyLock<Arc<Image>> =
    LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Svg, WORDMARK.into())));

static DARK_WORDMARK: LazyLock<Arc<Image>> = LazyLock::new(|| {
    let svg = WORDMARK
        .replace("#191919", "#e1e1e1")
        .replace("#292929", "#c1c1c1")
        .replace("#414141", "#d0d0d0")
        .replace("#5c5c5c", "#f0f0f0")
        .replace("#777777", "#ffffff");
    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
});

/// Use the full-color image renderer so each paper facet keeps its fill.
pub(crate) fn wordmark(cx: &App) -> impl IntoElement {
    let image = match theme::current(cx) {
        Theme::Light => &*LIGHT_WORDMARK,
        Theme::Dark => &*DARK_WORDMARK,
    };
    img(Arc::clone(image))
        .id("paperwing-wordmark")
        .role(Role::Image)
        .aria_label(NAME)
        .w(px(WORDMARK_WIDTH))
        .h(px(WORDMARK_HEIGHT))
        .flex_none()
}

/// Draw the running app's icon directly to preserve its transparent outline.
#[cfg(target_os = "macos")]
pub(crate) fn set_dock_icon() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{
        NSApplication, NSAutoresizingMaskOptions, NSImage, NSImageScaling, NSImageView,
    };
    use objc2_foundation::{NSData, NSPoint, NSRect};

    let main_thread =
        MainThreadMarker::new().expect("The Paperwing Dock icon is set on the AppKit main thread");
    let data = NSData::with_bytes(include_bytes!("../assets/paperwing-dock.icns"));
    let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };

    let dock = NSApplication::sharedApplication(main_thread).dockTile();
    let view = NSImageView::imageViewWithImage(&icon, main_thread);
    view.setFrame(NSRect::new(NSPoint::ZERO, dock.size()));
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    dock.setContentView(Some(&view));
    dock.display();
}
