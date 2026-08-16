// SPDX-License-Identifier: GPL-3.0-only

use crate::config::Config;
use crate::document::Document;
use crate::fl;
use crate::sane::{DeviceInfo, SaneContext, ScanCapabilities, ScanOutcome, ScanRequest};
use cosmic::app::context_drawer;
use cosmic::cosmic_config::{self, CosmicConfigEntry};
use cosmic::iced::alignment::{Horizontal, Vertical};
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::prelude::*;
use cosmic::widget::{self, about::About, menu};
use image::DynamicImage;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const APP_ICON: &[u8] = include_bytes!("../resources/icons/hicolor/scalable/apps/icon.svg");
const THUMBNAIL_SIZE: u32 = 120;

/// The application model stores app-specific state used to describe its interface and
/// drive its logic.
pub struct AppModel {
    /// Application state which is managed by the COSMIC runtime.
    core: cosmic::Core,
    /// Display a context drawer with the designated page if defined.
    context_page: ContextPage,
    /// The about page for this app.
    about: About,
    /// Key bindings for the application's menu bar.
    key_binds: HashMap<menu::KeyBind, MenuAction>,
    /// Configuration data that persists between application runs.
    config: Config,
    /// Where new session directories are created (see `Document::new`).
    sessions_base_dir: PathBuf,
    /// The process's single SANE session — see ADR 0004 for why this must
    /// not be created fresh per operation.
    sane_context: Arc<SaneContext>,
    /// SANE devices discovered by the last refresh.
    devices: Vec<DeviceInfo>,
    /// Index into `devices` of the currently selected scanner.
    selected_device: Option<usize>,
    /// Mode/resolution values the selected device actually supports.
    capabilities: ScanCapabilities,
    selected_mode: Option<usize>,
    selected_resolution: Option<usize>,
    /// Whether a device listing, capability query, scan, or export is in flight.
    busy: bool,
    /// Human-readable status line.
    status: String,
    /// The current multi-page scan session.
    document: Document,
    /// Index into `document.pages()` of the page shown in the main preview.
    selected_page: Option<usize>,
    /// Cached small previews, one per page, kept in sync with `document`.
    thumbnails: Vec<widget::image::Handle>,
    /// Cached full-size preview of `selected_page`.
    preview: Option<widget::image::Handle>,
}

/// Messages emitted by the application and its widgets.
#[derive(Debug, Clone)]
pub enum Message {
    LaunchUrl(String),
    ToggleContextPage(ContextPage),
    UpdateConfig(Config),
    RefreshDevices,
    DevicesLoaded(Result<Vec<DeviceInfo>, String>),
    SelectDevice(usize),
    CapabilitiesLoaded(Result<ScanCapabilities, String>),
    SelectMode(usize),
    SelectResolution(usize),
    StartScan,
    ScanFinished(Result<ScanOutcome, String>),
    SelectPage(usize),
    RotatePage { clockwise: bool },
    DeletePage,
    MovePageUp,
    MovePageDown,
    NewSession,
    ExportPdf,
    ExportPathChosen(Option<PathBuf>),
    ExportFinished(Result<PathBuf, String>),
}

/// Create a COSMIC application from the app model
impl cosmic::Application for AppModel {
    /// The async executor that will be used to run your application's commands.
    type Executor = cosmic::executor::Default;

    /// Data that your application receives to its init method.
    type Flags = ();

    /// Messages which the application and its widgets will emit.
    type Message = Message;

    /// Unique identifier in RDNN (reverse domain name notation) format.
    const APP_ID: &'static str = "io.github.fsvm88.scanrpaper";

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    /// Initializes the application with any given flags and startup commands.
    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        // Create the about widget
        let about = About::default()
            .name(fl!("app-title"))
            .icon(widget::icon::from_svg_bytes(APP_ICON))
            .version(env!("CARGO_PKG_VERSION"))
            .links([(fl!("repository"), REPOSITORY)])
            .license(env!("CARGO_PKG_LICENSE"));

        let sessions_base_dir = dirs::data_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("scanrpaper")
            .join("sessions");
        let document = Document::new(&sessions_base_dir).unwrap_or_else(|err| {
            eprintln!("failed to create session directory under {sessions_base_dir:?}: {err}");
            std::process::exit(1);
        });
        let sane_context = Arc::new(SaneContext::new().unwrap_or_else(|err| {
            eprintln!("failed to initialize SANE: {err}");
            std::process::exit(1);
        }));

        // Construct the app model with the runtime's core.
        let mut app = AppModel {
            core,
            context_page: ContextPage::default(),
            about,
            key_binds: HashMap::new(),
            // Optional configuration file for an application.
            config: cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
                .map(|context| match Config::get_entry(&context) {
                    Ok(config) => config,
                    Err((_errors, config)) => config,
                })
                .unwrap_or_default(),
            sessions_base_dir,
            sane_context,
            devices: Vec::new(),
            selected_device: None,
            capabilities: ScanCapabilities::default(),
            selected_mode: None,
            selected_resolution: None,
            busy: false,
            status: fl!("status-idle"),
            document,
            selected_page: None,
            thumbnails: Vec::new(),
            preview: None,
        };

        // Create a startup command that sets the window title.
        let title_command = app.update_title();
        let refresh_command = app.update(Message::RefreshDevices);

        (app, Task::batch([title_command, refresh_command]))
    }

    /// Elements to pack at the start of the header bar.
    fn header_start(&self) -> Vec<Element<'_, Self::Message>> {
        let menu_bar = menu::bar(vec![menu::Tree::with_children(
            menu::root(fl!("view")).apply(Element::from),
            menu::items(
                &self.key_binds,
                vec![menu::Item::Button(fl!("about"), None, MenuAction::About)],
            ),
        )]);

        vec![menu_bar.into()]
    }

    /// Display a context drawer if the context page is requested.
    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Self::Message>> {
        if !self.core.window.show_context {
            return None;
        }

        Some(match self.context_page {
            ContextPage::About => context_drawer::about(
                &self.about,
                |url| Message::LaunchUrl(url.to_string()),
                Message::ToggleContextPage(ContextPage::About),
            ),
        })
    }

    /// Describes the interface based on the current state of the application model.
    fn view(&self) -> Element<'_, Self::Message> {
        let space_s = cosmic::theme::spacing().space_s;

        let device_names: Vec<String> = self
            .devices
            .iter()
            .map(|d| format!("{} {}", d.vendor, d.model))
            .collect();
        let resolution_names: Vec<String> = self
            .capabilities
            .resolutions
            .iter()
            .map(|dpi| format!("{dpi} dpi"))
            .collect();

        let device_row = widget::row::with_capacity(3)
            .push(widget::dropdown(
                device_names,
                self.selected_device,
                Message::SelectDevice,
            ))
            .push(widget::dropdown(
                self.capabilities.modes.clone(),
                self.selected_mode,
                Message::SelectMode,
            ))
            .push(widget::dropdown(
                resolution_names,
                self.selected_resolution,
                Message::SelectResolution,
            ))
            .spacing(space_s)
            .align_y(Alignment::Center);

        let scan_row = widget::row::with_capacity(2)
            .push(
                widget::button::standard(fl!("refresh-devices"))
                    .on_press_maybe((!self.busy).then_some(Message::RefreshDevices)),
            )
            .push(
                widget::button::suggested(fl!("scan-button"))
                    .on_press_maybe((!self.busy && self.can_scan()).then_some(Message::StartScan)),
            )
            .spacing(space_s)
            .align_y(Alignment::Center);

        let session_row = widget::row::with_capacity(2)
            .push(
                widget::button::standard(fl!("new-session"))
                    .on_press_maybe((!self.busy).then_some(Message::NewSession)),
            )
            .push(widget::button::standard(fl!("export-pdf")).on_press_maybe(
                (!self.busy && !self.document.is_empty()).then_some(Message::ExportPdf),
            ))
            .spacing(space_s)
            .align_y(Alignment::Center);

        let status_row =
            widget::row::with_capacity(1).push(widget::text::body(self.status.clone()));

        let mut thumbnail_strip =
            widget::row::with_capacity(self.thumbnails.len()).spacing(space_s);
        for (index, handle) in self.thumbnails.iter().enumerate() {
            let is_selected = self.selected_page == Some(index);
            thumbnail_strip = thumbnail_strip.push(
                widget::button::custom(
                    widget::image(handle.clone())
                        .width(Length::Fixed(THUMBNAIL_SIZE as f32))
                        .height(Length::Fixed(THUMBNAIL_SIZE as f32)),
                )
                .class(if is_selected {
                    cosmic::theme::Button::Suggested
                } else {
                    cosmic::theme::Button::Standard
                })
                .on_press(Message::SelectPage(index)),
            );
        }

        let mut content = widget::column::with_capacity(6)
            .push(device_row)
            .push(scan_row)
            .push(session_row)
            .push(status_row)
            .push(thumbnail_strip)
            .spacing(space_s);

        if let Some(handle) = &self.preview {
            let page_count = self.document.pages().len();
            let index = self.selected_page.unwrap_or(0);
            let page_controls = widget::row::with_capacity(4)
                .push(
                    widget::button::standard(fl!("rotate-left"))
                        .on_press(Message::RotatePage { clockwise: false }),
                )
                .push(
                    widget::button::standard(fl!("rotate-right"))
                        .on_press(Message::RotatePage { clockwise: true }),
                )
                .push(
                    widget::button::standard(fl!("move-page-up"))
                        .on_press_maybe((index > 0).then_some(Message::MovePageUp)),
                )
                .push(
                    widget::button::standard(fl!("move-page-down"))
                        .on_press_maybe((index + 1 < page_count).then_some(Message::MovePageDown)),
                )
                .push(widget::button::destructive(fl!("delete-page")).on_press(Message::DeletePage))
                .spacing(space_s);

            content = content.push(page_controls).push(
                widget::image(handle.clone())
                    .width(Length::Fixed(500.0))
                    .height(Length::Shrink),
            );
        }

        widget::container(content.height(Length::Fill))
            .width(900)
            .apply(widget::container)
            .width(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
    }

    /// Register subscriptions for this application.
    fn subscription(&self) -> Subscription<Self::Message> {
        self.core()
            .watch_config::<Config>(Self::APP_ID)
            .map(|update| Message::UpdateConfig(update.config))
    }

    /// Handles messages emitted by the application and its widgets.
    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::ToggleContextPage(context_page) => {
                if self.context_page == context_page {
                    self.core.window.show_context = !self.core.window.show_context;
                } else {
                    self.context_page = context_page;
                    self.core.window.show_context = true;
                }
            }

            Message::UpdateConfig(config) => {
                self.config = config;
            }

            Message::LaunchUrl(url) => match open::that_detached(&url) {
                Ok(()) => {}
                Err(err) => {
                    eprintln!("failed to open {url:?}: {err}");
                }
            },

            Message::RefreshDevices => {
                self.busy = true;
                self.status = fl!("status-listing");
                let sane_context = self.sane_context.clone();
                return cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || sane_context.list_devices())
                        .await
                        .unwrap_or_else(|err| Err(err.to_string()));
                    Message::DevicesLoaded(result)
                });
            }

            Message::DevicesLoaded(result) => {
                self.busy = false;
                match result {
                    Ok(devices) => {
                        self.selected_device = (!devices.is_empty()).then_some(0);
                        self.status = if devices.is_empty() {
                            fl!("no-devices")
                        } else {
                            fl!("status-idle")
                        };
                        self.devices = devices;
                        if let Some(index) = self.selected_device {
                            return self.update(Message::SelectDevice(index));
                        }
                    }
                    Err(message) => {
                        self.status = fl!("status-error", message = message);
                    }
                }
            }

            Message::SelectDevice(index) => {
                self.selected_device = Some(index);
                self.capabilities = ScanCapabilities::default();
                self.selected_mode = None;
                self.selected_resolution = None;
                let Some(device) = self.devices.get(index) else {
                    return Task::none();
                };
                let device_name = device.name.clone();
                self.busy = true;
                let sane_context = self.sane_context.clone();
                return cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        sane_context.describe_options(&device_name)
                    })
                    .await
                    .unwrap_or_else(|err| Err(err.to_string()));
                    Message::CapabilitiesLoaded(result)
                });
            }

            Message::CapabilitiesLoaded(result) => {
                self.busy = false;
                match result {
                    Ok(capabilities) => {
                        self.selected_mode = capabilities.modes.iter().position(|m| m == "Color");
                        self.selected_resolution = capabilities
                            .resolutions
                            .iter()
                            .position(|dpi| *dpi == 300)
                            .or(Some(0));
                        if self.selected_mode.is_none() && !capabilities.modes.is_empty() {
                            self.selected_mode = Some(0);
                        }
                        self.capabilities = capabilities;
                    }
                    Err(message) => {
                        self.status = fl!("status-error", message = message);
                    }
                }
            }

            Message::SelectMode(index) => {
                self.selected_mode = Some(index);
            }

            Message::SelectResolution(index) => {
                self.selected_resolution = Some(index);
            }

            Message::StartScan => {
                let Some(request) = self.build_scan_request() else {
                    return Task::none();
                };

                self.busy = true;
                self.status = fl!("status-scanning");
                let sane_context = self.sane_context.clone();

                return cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || sane_context.scan(&request))
                        .await
                        .unwrap_or_else(|err| Err(err.to_string()));
                    Message::ScanFinished(result)
                });
            }

            Message::ScanFinished(result) => {
                self.busy = false;
                match result {
                    Ok(outcome) => {
                        self.add_scanned_page(outcome);
                    }
                    Err(message) => {
                        self.status = fl!("status-error", message = message);
                    }
                }
            }

            Message::SelectPage(index) => {
                self.selected_page = Some(index);
                self.refresh_preview();
            }

            Message::RotatePage { clockwise } => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.rotate(index, clockwise) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.refresh_thumbnails();
                    self.refresh_preview();
                }
            }

            Message::DeletePage => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.remove(index) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    let page_count = self.document.pages().len();
                    self.selected_page = (page_count > 0).then_some(index.min(page_count - 1));
                    self.refresh_thumbnails();
                    self.refresh_preview();
                }
            }

            Message::MovePageUp => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.move_up(index) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.selected_page = Some(index.saturating_sub(1));
                    self.refresh_thumbnails();
                    self.refresh_preview();
                }
            }

            Message::MovePageDown => {
                if let Some(index) = self.selected_page {
                    if let Err(err) = self.document.move_down(index) {
                        self.status = fl!("status-error", message = err.to_string());
                    }
                    self.selected_page =
                        Some((index + 1).min(self.document.pages().len().saturating_sub(1)));
                    self.refresh_thumbnails();
                    self.refresh_preview();
                }
            }

            Message::NewSession => match Document::new(&self.sessions_base_dir) {
                Ok(document) => {
                    self.document = document;
                    self.selected_page = None;
                    self.thumbnails.clear();
                    self.preview = None;
                    self.status = fl!("status-idle");
                }
                Err(err) => {
                    self.status = fl!("status-error", message = err.to_string());
                }
            },

            Message::ExportPdf => {
                self.busy = true;
                self.status = fl!("status-exporting");
                return cosmic::task::future(async move {
                    let dialog = cosmic::dialog::file_chooser::save::Dialog::new()
                        .title(fl!("export-dialog-title"))
                        .file_name("scan.pdf".to_string());
                    let path = match dialog.save_file().await {
                        Ok(response) => response.url().and_then(|url| url.to_file_path().ok()),
                        Err(_) => None,
                    };
                    Message::ExportPathChosen(path)
                });
            }

            Message::ExportPathChosen(path) => {
                let Some(path) = path else {
                    self.busy = false;
                    self.status = fl!("status-idle");
                    return Task::none();
                };
                let pages: Vec<DynamicImage> = (0..self.document.pages().len())
                    .filter_map(|index| self.document.load_page_image(index).ok())
                    .collect();
                let dpi = self
                    .selected_resolution
                    .and_then(|index| self.capabilities.resolutions.get(index))
                    .copied()
                    .unwrap_or(300) as f32;

                return cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        crate::export::write_pdf(&pages, dpi, &path)?;
                        Ok(path)
                    })
                    .await
                    .unwrap_or_else(|err| Err(err.to_string()));
                    Message::ExportFinished(result)
                });
            }

            Message::ExportFinished(result) => {
                self.busy = false;
                match result {
                    Ok(path) => {
                        self.status = fl!("status-exported", path = path.display().to_string());
                    }
                    Err(message) => {
                        self.status = fl!("status-error", message = message);
                    }
                }
            }
        }
        Task::none()
    }
}

impl AppModel {
    fn can_scan(&self) -> bool {
        self.selected_device.is_some()
            && self.selected_mode.is_some()
            && self.selected_resolution.is_some()
    }

    fn build_scan_request(&self) -> Option<ScanRequest> {
        let device = self.devices.get(self.selected_device?)?;
        let mode = self.capabilities.modes.get(self.selected_mode?)?;
        let resolution = *self
            .capabilities
            .resolutions
            .get(self.selected_resolution?)?;
        Some(ScanRequest {
            device_name: device.name.clone(),
            mode: mode.clone(),
            resolution,
        })
    }

    /// Persists a completed scan as the document's next page. Runs on the
    /// UI thread synchronously: unlike the multi-second SANE calls (which go
    /// through `spawn_blocking`), a page's PNG write + manifest rename is a
    /// few local-disk milliseconds, not worth another round-trip through the
    /// blocking-task pool.
    fn add_scanned_page(&mut self, outcome: ScanOutcome) {
        match self.document.add_page(&outcome.image) {
            Ok(()) => {
                let index = self.document.pages().len() - 1;
                self.selected_page = Some(index);
                let session = self
                    .document
                    .session_dir()
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.status = fl!(
                    "status-page-added",
                    page = (index + 1).to_string(),
                    session = session
                );
                if !outcome.warnings.is_empty() {
                    self.status.push_str(" — ");
                    self.status.push_str(&outcome.warnings.join("; "));
                }
                self.refresh_thumbnails();
                self.refresh_preview();
            }
            Err(err) => {
                self.status = fl!("status-error", message = err.to_string());
            }
        }
    }

    fn refresh_thumbnails(&mut self) {
        self.thumbnails = (0..self.document.pages().len())
            .filter_map(|index| self.document.load_page_image(index).ok())
            .map(|image| to_thumbnail_handle(&image))
            .collect();
    }

    fn refresh_preview(&mut self) {
        self.preview = self
            .selected_page
            .and_then(|index| self.document.load_page_image(index).ok())
            .map(|image| to_handle(&image));
    }

    /// Updates the header and window titles.
    pub fn update_title(&mut self) -> Task<cosmic::Action<Message>> {
        if let Some(id) = self.core.main_window_id() {
            self.set_window_title(fl!("app-title"), id)
        } else {
            Task::none()
        }
    }
}

fn to_handle(image: &DynamicImage) -> widget::image::Handle {
    let rgba = image.to_rgba8();
    widget::image::Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
}

fn to_thumbnail_handle(image: &DynamicImage) -> widget::image::Handle {
    let rgba = image::imageops::thumbnail(&image.to_rgba8(), THUMBNAIL_SIZE, THUMBNAIL_SIZE);
    widget::image::Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
}

/// The context page to display in the context drawer.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ContextPage {
    #[default]
    About,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuAction {
    About,
}

impl menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Self::Message {
        match self {
            MenuAction::About => Message::ToggleContextPage(ContextPage::About),
        }
    }
}
