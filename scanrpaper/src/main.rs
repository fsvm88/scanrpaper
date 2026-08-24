// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod config;
mod djvu;
mod document;
mod export;
mod i18n;
mod logging;
mod ocr;
mod sane;
mod unpaper;

fn main() -> cosmic::iced::Result {
    // Before anything else — `tracing::*!` calls anywhere in startup
    // (device probing, config load, ...) need the subscriber installed
    // first, and the handle has to reach `AppModel::init` through `Flags`
    // since `cosmic::app::run` owns constructing it.
    let debug_log = logging::init();

    // Get the system's preferred languages.
    let requested_languages = i18n_embed::DesktopLanguageRequester::requested_languages();

    // Enable localizations to be applied.
    i18n::init(&requested_languages);

    // Settings for configuring the application window and iced runtime.
    // Cosmic's own default (1024x768) let the window shrink to a size
    // that clipped/wrapped the top bar's dropdowns and quick-export
    // buttons. Opened at 1600x1000 now: the top bar is titled cards, and
    // long device names ("Brother DCP-L3520CDW" over eSCL) plus the
    // profiles row want more width than the old 1280 default gave them;
    // 1000 height still fits a 1080p panel with room to spare. The
    // minimum stays at the old default so the top bar keeps its room
    // even if the user shrinks the window.
    let settings = cosmic::app::Settings::default()
        .size(cosmic::iced::Size::new(1600.0, 1000.0))
        .size_limits(
            cosmic::iced::Limits::NONE
                .min_width(1280.0)
                .min_height(960.0),
        );

    // Starts the application's event loop, passing the debug-log handle
    // through as flags so `AppModel::init` can store it.
    cosmic::app::run::<app::AppModel>(settings, debug_log)
}
