use std::{
    ffi::CStr,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use maolan_baseview::iced::{
    Alignment, Element, Length, Task, Theme,
    alignment::{Horizontal, Vertical},
    widget::{checkbox, column, container, row},
};
#[cfg(target_os = "macos")]
use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
use maolan_clap::ffi::CLAP_WINDOW_API_WIN32;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
use maolan_clap::ffi::CLAP_WINDOW_API_X11;
use maolan_widgets::{vertical_ticks::vertical_ticks, vu_meter::vu_meter};
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
))]
use raw_window_handle::RawWindowHandle;
use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle};

use crate::{
    common::{
        bus,
        instances::{self, InstanceState},
        peak_history::PeakHistoryWidget,
        preset::{self, PresetProvider, PresetUi},
    },
    gate::{params::ParamId, plugin::SharedState},
};

pub const EDITOR_WIDTH: u32 = 1024;
pub const EDITOR_HEIGHT: u32 = 720;

pub fn preferred_api() -> &'static CStr {
    #[cfg(target_os = "windows")]
    {
        CLAP_WINDOW_API_WIN32
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    {
        CLAP_WINDOW_API_X11
    }
    #[cfg(target_os = "macos")]
    {
        CLAP_WINDOW_API_COCOA
    }
}

pub fn is_api_supported(api: &CStr, _is_floating: bool) -> bool {
    api == preferred_api()
}

pub enum ParentWindowHandle {
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    X11(usize),
    #[cfg(target_os = "macos")]
    Cocoa(*mut std::ffi::c_void),
    #[cfg(target_os = "windows")]
    Win32(*mut std::ffi::c_void),
}

impl HasWindowHandle for ParentWindowHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        match self {
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
            ParentWindowHandle::X11(window) => {
                let handle = raw_window_handle::XlibWindowHandle::new(*window as _);
                Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Xlib(handle)) })
            }
            #[cfg(target_os = "windows")]
            ParentWindowHandle::Win32(hwnd) => {
                let handle = raw_window_handle::Win32WindowHandle::new(
                    std::num::NonZeroIsize::new(*hwnd as isize).unwrap(),
                );
                Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
            }
            #[cfg(target_os = "macos")]
            ParentWindowHandle::Cocoa(ns_view) => {
                let handle = raw_window_handle::AppKitWindowHandle::new(
                    std::ptr::NonNull::new(*ns_view).expect("null NSView"),
                );
                Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::AppKit(handle)) })
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Instances(instances::Message),
    ToggleInstances,
    UiTick,
    Preset(preset::Msg),
}

impl From<preset::Msg> for Message {
    fn from(msg: preset::Msg) -> Self {
        Message::Preset(msg)
    }
}

struct State {
    shared: Arc<SharedState>,
    visual_write_position: f32,
    display_initialized: bool,
    last_ui_tick: Instant,
    instances: InstanceState,
    show_instances: bool,
    preset_ui: PresetUi,
}

impl Drop for State {
    fn drop(&mut self) {
        bus::remove_needs(bus::NEED_FFT | bus::NEED_HISTORY);
    }
}

fn init(shared: Arc<SharedState>) -> (State, Task<Message>) {
    bus::add_needs(bus::NEED_FFT | bus::NEED_HISTORY);
    (
        State {
            instances: InstanceState::new(shared.own_slot(), bus::PluginType::Gate),
            shared,
            visual_write_position: 0.0,
            display_initialized: false,
            last_ui_tick: Instant::now(),
            show_instances: false,
            preset_ui: PresetUi::new(SharedState::DIR_NAME),
        },
        next_ui_tick_task(),
    )
}

fn next_ui_tick_task() -> Task<Message> {
    Task::perform(
        async move {
            thread::sleep(Duration::from_millis(16));
        },
        |_| Message::UiTick,
    )
}

fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::Instances(message) => instances::update(&mut state.instances, message),
        Message::ToggleInstances => {
            state.show_instances = !state.show_instances;
            if !state.show_instances {
                state.instances.select(state.shared.own_slot());
            }
        }
        Message::UiTick => {
            state.instances.refresh();
            state
                .instances
                .set_sample_rate(state.shared.sample_rate() as f32);
            state.instances.set_gate_meter(state.shared.meter());
            let now = Instant::now();
            let elapsed = now.duration_since(state.last_ui_tick).as_secs_f32();
            state.last_ui_tick = now;
            let (write_position, bins_per_second) = state.shared.display_timing();
            if state.display_initialized {
                let next_position = state.visual_write_position + bins_per_second * elapsed;
                state.visual_write_position = if state.visual_write_position <= write_position {
                    next_position.min(write_position)
                } else {
                    write_position
                };
            } else {
                state.visual_write_position = write_position;
                state.display_initialized = true;
            }
            return next_ui_tick_task();
        }
        Message::Preset(msg) => {
            preset::update(&mut state.preset_ui, msg, state.shared.as_ref());
        }
    }
    Task::none()
}

fn view(state: &State) -> Element<'_, Message> {
    let channels = (state.shared.params.get(ParamId::Channels).round() as usize).clamp(1, 2);

    let peaks = PeakHistoryWidget::new(
        state.shared.clone(),
        state.visual_write_position,
        state.instances.show_original_signal(),
        state.instances.show_processed_signal(),
        channels >= 2,
    )
    .view();
    let main_display: Element<'_, Message> = if state.show_instances {
        instances::view(&state.instances).map(Message::Instances)
    } else {
        peaks
    };
    let input_gain = instances::input_gain_slider(&state.instances).map(Message::Instances);
    let output_gain = instances::output_gain_slider(&state.instances).map(Message::Instances);
    let display_row = row![
        input_gain,
        vertical_ticks(),
        vu_meter(channels, state.shared.input_levels_db()),
        main_display,
        vu_meter(channels, state.shared.output_levels_db()),
        vertical_ticks(),
        output_gain,
    ]
    .spacing(8)
    .height(Length::Fill)
    .align_y(Alignment::Center);

    let mut content = column![
        preset::bar_with(
            &state.preset_ui,
            checkbox(state.show_instances)
                .label("Instances")
                .on_toggle(|_| Message::ToggleInstances)
                .into(),
        ),
        display_row,
    ]
    .spacing(14)
    .width(Length::Fill)
    .align_x(Alignment::Center);
    if state.show_instances {
        content = content.push(
            container(instances::controls_view(&state.instances).map(Message::Instances))
                .width(Length::Fill)
                .height(Length::Fixed(190.0)),
        );
    } else {
        content = content.push(
            container(instances::gate_controls(&state.instances).map(Message::Instances))
                .width(Length::Fill)
                .height(Length::Fixed(190.0)),
        );
    }

    container(content)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center)
        .into()
}

fn theme(_state: &State) -> Theme {
    Theme::TokyoNight
}

fn build_app(shared: Arc<SharedState>) -> impl maolan_baseview::iced::Program {
    maolan_baseview::iced::application(move || init(shared.clone()), update, view)
        .font(maolan_widgets::iced_fonts::LUCIDE_FONT_BYTES)
        .theme(theme)
        .run()
}

pub struct App;

impl crate::common::gui_bridge::GuiApp<super::plugin::SharedState> for App {
    type Parent = ParentWindowHandle;

    fn title() -> String {
        String::from("Maolan Gate")
    }

    fn size() -> (u32, u32) {
        (EDITOR_WIDTH, EDITOR_HEIGHT)
    }

    fn always_redraw() -> bool {
        false
    }

    fn notify_closed_on_hide() -> bool {
        true
    }

    fn opens_parented_window() -> bool {
        true
    }

    fn preferred_api() -> &'static CStr {
        preferred_api()
    }

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd"
    ))]
    fn parent_from_window(
        window: &maolan_clap::ffi::clap_window,
        api: &CStr,
    ) -> Option<Self::Parent> {
        crate::gate::gui::parent_from_window(window, api)
    }

    fn build_app(
        shared: std::sync::Arc<super::plugin::SharedState>,
    ) -> impl maolan_baseview::iced::Program {
        build_app(shared)
    }
}

pub type GuiBridge = crate::common::gui_bridge::GuiBridge<super::plugin::SharedState, App>;

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
))]
pub fn parent_from_window(
    window: &maolan_clap::ffi::clap_window,
    api: &CStr,
) -> Option<ParentWindowHandle> {
    use maolan_clap::ffi::{CLAP_WINDOW_API_COCOA, CLAP_WINDOW_API_WIN32, CLAP_WINDOW_API_X11};
    if api == CLAP_WINDOW_API_X11 {
        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
        {
            Some(ParentWindowHandle::X11(unsafe {
                window.clap_window__.x11 as usize
            }))
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")))]
        {
            None
        }
    } else if api == CLAP_WINDOW_API_WIN32 {
        #[cfg(target_os = "windows")]
        {
            Some(ParentWindowHandle::Win32(unsafe {
                window.clap_window__.win32
            }))
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    } else if api == CLAP_WINDOW_API_COCOA {
        #[cfg(target_os = "macos")]
        {
            Some(ParentWindowHandle::Cocoa(unsafe {
                window.clap_window__.cocoa
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    } else {
        None
    }
}
