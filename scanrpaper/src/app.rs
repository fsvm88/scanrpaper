// SPDX-License-Identifier: GPL-3.0-only

use crate::config::Config;
use crate::fl;
use crate::sane::{self, DeviceInfo, ScanRequest};
use cosmic::app::context_drawer;
use cosmic::cosmic_config::{self, CosmicConfigEntry};
use cosmic::iced::alignment::{Horizontal, Vertical};
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::prelude::*;
use cosmic::widget::{self, about::About, menu};
use std::collections::HashMap;
use std::path::PathBuf;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const APP_ICON: &[u8] = include_bytes!("../resources/icons/hicolor/scalable/apps/icon.svg");

/// Fixed scan settings for this milestone — device/resolution/mode pickers
/// come later (roadmap.md Phase 2/3). Matches what the CLI spike validated
/// against the Brother DCP-L3520CDW over eSCL.
const SCAN_MODE: &str = "Color";
const SCAN_RESOLUTION_DPI: i32 = 300;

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
    /// SANE devices discovered by the last refresh.
    devices: Vec<DeviceInfo>,
    /// Index into `devices` of the currently selected scanner.
    selected_device: Option<usize>,
    /// Whether a device listing or scan is currently in flight.
    busy: bool,
    /// Human-readable status line.
    status: String,
    /// Preview of the most recently completed scan.
    scanned_image: Option<widget::image::Handle>,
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
    StartScan,
    ScanFinished(Result<(widget::image::Handle, PathBuf), String>),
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
            devices: Vec::new(),
            selected_device: None,
            busy: false,
            status: fl!("status-idle"),
            scanned_image: None,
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
            .map(|d| format!("{} {} ({})", d.vendor, d.model, d.name))
            .collect();

        let device_row = widget::row::with_capacity(3)
            .push(widget::dropdown(
                device_names,
                self.selected_device,
                Message::SelectDevice,
            ))
            .push(
                widget::button::standard(fl!("refresh-devices"))
                    .on_press_maybe((!self.busy).then_some(Message::RefreshDevices)),
            )
            .push(
                widget::button::suggested(fl!("scan-button")).on_press_maybe(
                    (!self.busy && self.selected_device.is_some()).then_some(Message::StartScan),
                ),
            )
            .spacing(space_s)
            .align_y(Alignment::Center);

        let status_row =
            widget::row::with_capacity(1).push(widget::text::body(self.status.clone()));

        let mut content = widget::column::with_capacity(3)
            .push(device_row)
            .push(status_row)
            .spacing(space_s);

        if let Some(handle) = &self.scanned_image {
            content = content.push(
                widget::image(handle.clone())
                    .width(Length::Fixed(500.0))
                    .height(Length::Shrink),
            );
        }

        widget::container(content.height(Length::Fill))
            .width(700)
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
                return cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(sane::list_devices)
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
                    }
                    Err(message) => {
                        self.status = fl!("status-error", message = message);
                    }
                }
            }

            Message::SelectDevice(index) => {
                self.selected_device = Some(index);
            }

            Message::StartScan => {
                let Some(device) = self
                    .selected_device
                    .and_then(|index| self.devices.get(index))
                else {
                    return Task::none();
                };

                self.busy = true;
                self.status = fl!("status-scanning");

                let request = ScanRequest {
                    device_name: device.name.clone(),
                    mode: SCAN_MODE.to_string(),
                    resolution: SCAN_RESOLUTION_DPI,
                };

                return cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let image = sane::scan(&request)?;
                        let rgba = image.to_rgba8();
                        let (width, height) = (rgba.width(), rgba.height());
                        let handle =
                            widget::image::Handle::from_rgba(width, height, rgba.into_raw());

                        let path = std::env::current_dir()
                            .unwrap_or_default()
                            .join("scanrpaper-scan.png");
                        image.save(&path).map_err(|err| err.to_string())?;

                        Ok((handle, path))
                    })
                    .await
                    .unwrap_or_else(|err| Err(err.to_string()));

                    Message::ScanFinished(result)
                });
            }

            Message::ScanFinished(result) => {
                self.busy = false;
                match result {
                    Ok((handle, path)) => {
                        self.scanned_image = Some(handle);
                        self.status = fl!("status-saved", path = path.display().to_string());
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
    /// Updates the header and window titles.
    pub fn update_title(&mut self) -> Task<cosmic::Action<Message>> {
        if let Some(id) = self.core.main_window_id() {
            self.set_window_title(fl!("app-title"), id)
        } else {
            Task::none()
        }
    }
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
