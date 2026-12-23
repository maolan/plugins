use std::{
    ffi::CStr,
    sync::{Arc, atomic::Ordering},
};

#[cfg(target_os = "macos")]
use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
use maolan_clap::ffi::CLAP_WINDOW_API_WIN32;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
use maolan_clap::ffi::CLAP_WINDOW_API_X11;

use maolan_baseview::iced::{
    Alignment, Element, Length, Task, Theme,
    alignment::{Horizontal, Vertical},
    widget::{checkbox, column, container, pick_list, row, text},
};
use maolan_widgets::{
    app::options::{PIANO_SCALE_ROOT_ALL, PianoScale},
    knob::Knob,
};
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
))]
use raw_window_handle::RawWindowHandle;
use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle};

use crate::common::preset::{self, PresetProvider, PresetUi};
use crate::correct::{
    params::{self, PARAMS, ParamId, value_text},
    plugin::SharedState,
};
use crate::tuner::dsp::format_note;

pub const EDITOR_WIDTH: u32 = 560;
pub const EDITOR_HEIGHT: u32 = 390;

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
enum Message {
    ParamChanged(ParamId, f32),
    ParamReleased(ParamId),
    Select(ParamId, usize),
    ToggleFormants(bool),
    Poll,
    Preset(preset::Msg),
}

impl From<preset::Msg> for Message {
    fn from(msg: preset::Msg) -> Self {
        Message::Preset(msg)
    }
}

struct State {
    shared: Arc<SharedState>,
    active_gestures: Vec<bool>,
    preset_ui: PresetUi,
}

fn init(shared: Arc<SharedState>) -> (State, Task<Message>) {
    (
        State {
            shared,
            active_gestures: vec![false; ParamId::COUNT],
            preset_ui: PresetUi::new(SharedState::DIR_NAME),
        },
        Task::none(),
    )
}

fn set_discrete(state: &State, id: ParamId, value: f64) {
    state.shared.mark_gesture_begin_pending(id);
    state.shared.set_param_outbound_only(id, value);
    state.shared.mark_gesture_end_pending(id);
}

fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::ParamChanged(id, value) => {
            let index = id.as_index();
            if !state.active_gestures[index] {
                state.active_gestures[index] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state.shared.set_param_outbound_only(id, value as f64);
        }
        Message::ParamReleased(id) => {
            let index = id.as_index();
            if state.active_gestures[index] {
                state.active_gestures[index] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::Select(id, index) => set_discrete(state, id, index as f64),
        Message::ToggleFormants(enabled) => {
            set_discrete(
                state,
                ParamId::FormantCorrection,
                if enabled { 1.0 } else { 0.0 },
            );
        }
        Message::Poll => {}
        Message::Preset(msg) => {
            preset::update(&mut state.preset_ui, msg, state.shared.as_ref());
        }
    }
    Task::none()
}

fn knob<'a>(id: ParamId, label: &'a str, state: &'a State) -> Element<'a, Message> {
    let value = state.shared.params.get(id) as f32;
    let def = PARAMS[id.as_index()];
    maolan_widgets::knob::knob(
        Knob {
            label: label.to_string(),
            value,
            range: def.min as f32..=def.max as f32,
            default: def.default as f32,
            step: def.step as f32,
            value_text: value_text(id, value as f64),
            assigned: false,
        },
        move |value| Message::ParamChanged(id, value),
        Message::ParamReleased(id),
    )
}

fn view(state: &State) -> Element<'_, Message> {
    let detected = state.shared.detected.load(Ordering::Relaxed);
    let detected_note = state.shared.detected_note.load(Ordering::Relaxed) as f32;
    let target_note = state.shared.target_note.load(Ordering::Relaxed) as f32;
    let cents = state.shared.cents.load(Ordering::Relaxed) as f32;
    let shift = state.shared.shift_semitones.load(Ordering::Relaxed) as f32;
    let clarity = state.shared.clarity.load(Ordering::Relaxed) as f32;
    let notes = if detected {
        format!(
            "{} → {}",
            format_note(detected_note),
            format_note(target_note)
        )
    } else {
        "-- → --".to_string()
    };
    let correction = if detected {
        format!(
            "{cents:+.0} cents   {shift:+.2} semitones   clarity {:.0}%",
            clarity * 100.0
        )
    } else {
        "No stable pitch detected".to_string()
    };

    let selected_scale = params::scale(state.shared.params.get(ParamId::Scale));
    let scale_picker = pick_list(PianoScale::ALL.to_vec(), Some(selected_scale), |scale| {
        let index = PianoScale::ALL
            .iter()
            .position(|candidate| *candidate == scale)
            .unwrap_or(params::DEFAULT_SCALE_INDEX);
        Message::Select(ParamId::Scale, index)
    })
    .width(Length::Fixed(210.0));
    let selected_root = params::root(state.shared.params.get(ParamId::Root));
    let root_picker = pick_list(PIANO_SCALE_ROOT_ALL.to_vec(), Some(selected_root), |root| {
        Message::Select(ParamId::Root, root.semitone() as usize)
    })
    .width(Length::Fixed(70.0));
    let formants = checkbox(state.shared.params.get_bool(ParamId::FormantCorrection))
        .label("Formant Correction")
        .on_toggle(Message::ToggleFormants);

    container(
        column![
            preset::bar(&state.preset_ui),
            column![text(notes).size(48), text(correction).size(12),]
                .spacing(6)
                .align_x(Alignment::Center),
            row![
                column![text("Scale").size(11), scale_picker].spacing(4),
                column![text("Root").size(11), root_picker].spacing(4),
                container(formants).padding(12),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
            row![
                knob(ParamId::Strength, "Strength", state),
                knob(ParamId::Response, "Response", state),
                knob(ParamId::ReferenceHz, "Reference", state),
                knob(ParamId::ClarityThreshold, "Clarity", state),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(14)
        .align_x(Alignment::Center),
    )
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
        .subscription(|_state| maolan_baseview::iced::poll_events().map(|_| Message::Poll))
        .theme(theme)
        .run()
}

pub struct App;

impl crate::common::gui_bridge::GuiApp<super::plugin::SharedState> for App {
    type Parent = ParentWindowHandle;

    fn title() -> String {
        String::from("Maolan Correct")
    }

    fn size() -> (u32, u32) {
        (EDITOR_WIDTH, EDITOR_HEIGHT)
    }

    fn always_redraw() -> bool {
        true
    }

    fn notify_closed_on_hide() -> bool {
        false
    }

    fn opens_parented_window() -> bool {
        false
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
        crate::correct::gui::parent_from_window(window, api)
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
