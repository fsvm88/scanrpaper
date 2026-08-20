// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod config;
mod djvu;
mod document;
mod export;
mod i18n;
mod ocr;
mod sane;
mod unpaper;

fn main() -> cosmic::iced::Result {
    // Get the system's preferred languages.
    let requested_languages = i18n_embed::DesktopLanguageRequester::requested_languages();

    // Enable localizations to be applied.
    i18n::init(&requested_languages);

    // Settings for configuring the application window and iced runtime.
    // Cosmic's own default (1024x768) let the window shrink to a size
    // that clipped/wrapped the top bar's dropdowns and quick-export
    // buttons — floor it at 25% bigger in both dimensions (1280x960) and
    // open at that size by default, so the top bar always has room.
    let settings = cosmic::app::Settings::default()
        .size(cosmic::iced::Size::new(1280.0, 960.0))
        .size_limits(
            cosmic::iced::Limits::NONE
                .min_width(1280.0)
                .min_height(960.0),
        );

    // Starts the application's event loop with `()` as the application's flags.
    cosmic::app::run::<app::AppModel>(settings, ())
}
