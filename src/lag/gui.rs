use std::{ffi::CStr, sync::Arc};

use maolan_baseview::iced::{
    Alignment, Element, Length, Task, Theme,
    alignment::{Horizontal, Vertical},
    widget::{column, container, row, text},
};
#[cfg(target_os = "macos")]
use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
use maolan_clap::ffi::CLAP_WINDOW_API_WIN32;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
use maolan_clap::ffi::CLAP_WINDOW_API_X11;
use maolan_widgets::{knob::Knob, multi_toggler::horizontal_multi_toggler};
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
    common::preset::{self, PresetProvider, PresetUi},
    lag::{
        dsp::MAX_DELAY_SAMPLES,
        params::{PARAMS, ParamId},
        plugin::SharedState,
    },
};

pub const EDITOR_WIDTH: u32 = 540;
pub const EDITOR_HEIGHT: u32 = 300;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelayUnit {
    Samples,
    Milliseconds,
}

#[derive(Debug, Clone)]
pub enum Message {
    SetParam(ParamId, f32),
    ReleaseParam(ParamId),
    SetChannels(usize),
    SetLinked(bool),
    SetUnit(usize),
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
    unit: DelayUnit,
    preset_ui: PresetUi,
}

fn init(shared: Arc<SharedState>) -> (State, Task<Message>) {
    (
        State {
            shared,
            active_gestures: vec![false; ParamId::COUNT],
            unit: DelayUnit::Samples,
            preset_ui: PresetUi::new(SharedState::DIR_NAME),
        },
        Task::none(),
    )
}

fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::SetParam(id, value) => {
            let value = match state.unit {
                DelayUnit::Samples => value,
                DelayUnit::Milliseconds => value * state.shared.sample_rate() as f32 / 1_000.0,
            };
            let index = id.as_index();
            if !state.active_gestures[index] {
                state.active_gestures[index] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state.shared.set_param_outbound_only(id, value as f64);
            if matches!(id, ParamId::Left | ParamId::Right)
                && state.shared.params.get_bool(ParamId::Link)
            {
                let other = if id == ParamId::Left {
                    ParamId::Right
                } else {
                    ParamId::Left
                };
                state.shared.set_param_outbound_only(other, value as f64);
            }
        }
        Message::ReleaseParam(id) => {
            let index = id.as_index();
            if state.active_gestures[index] {
                state.active_gestures[index] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::SetChannels(index) => {
            state.shared.mark_gesture_begin_pending(ParamId::Channels);
            state
                .shared
                .set_param_outbound_only(ParamId::Channels, (index + 1) as f64);
            state.shared.mark_gesture_end_pending(ParamId::Channels);
        }
        Message::SetLinked(linked) => {
            state.shared.mark_gesture_begin_pending(ParamId::Link);
            state
                .shared
                .set_param_outbound_only(ParamId::Link, if linked { 1.0 } else { 0.0 });
            state.shared.mark_gesture_end_pending(ParamId::Link);
            if linked {
                let left = state.shared.params.get(ParamId::Left);
                state.shared.set_param_outbound_only(ParamId::Right, left);
            }
        }
        Message::SetUnit(index) => {
            state.unit = if index == 1 {
                DelayUnit::Milliseconds
            } else {
                DelayUnit::Samples
            };
        }
        Message::Preset(msg) => {
            preset::update(&mut state.preset_ui, msg, state.shared.as_ref());
        }
    }
    Task::none()
}

fn view(state: &State) -> Element<'_, Message> {
    let channels = state.shared.channels() as usize;
    let channels_toggle = horizontal_multi_toggler(
        ["Mono", "Stereo"],
        channels.saturating_sub(1),
        Message::SetChannels,
    );
    let linked = state.shared.params.get_bool(ParamId::Link);
    let link_toggle = column![
        text("Link"),
        horizontal_multi_toggler(["Off", "On"], usize::from(linked), |index| {
            Message::SetLinked(index == 1)
        })
    ]
    .spacing(4)
    .align_x(Alignment::Center);
    let unit_toggle = horizontal_multi_toggler(
        ["Samples", "ms"],
        usize::from(state.unit == DelayUnit::Milliseconds),
        Message::SetUnit,
    );
    let configuration: Element<'_, Message> = if channels == 2 {
        row![channels_toggle, unit_toggle, link_toggle]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    } else {
        row![channels_toggle, unit_toggle]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    };
    let sample_rate = state.shared.sample_rate() as f32;
    let left_knob = knob(
        if channels == 2 { "Left" } else { "Lag" },
        ParamId::Left,
        state.shared.params.get(ParamId::Left) as f32,
        state.unit,
        sample_rate,
    );
    let controls: Element<'_, Message> = if channels == 2 {
        let right_value = if linked {
            state.shared.params.get(ParamId::Left)
        } else {
            state.shared.params.get(ParamId::Right)
        } as f32;
        row![
            left_knob,
            knob(
                "Right",
                ParamId::Right,
                right_value,
                state.unit,
                sample_rate
            ),
        ]
        .spacing(24)
        .align_y(Alignment::Center)
        .into()
    } else {
        left_knob
    };

    let content = column![preset::bar(&state.preset_ui), configuration, controls]
        .spacing(24)
        .align_x(Alignment::Start);

    container(content)
        .padding(24)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Left)
        .align_y(Vertical::Top)
        .into()
}

fn knob(
    label: &'static str,
    id: ParamId,
    samples: f32,
    unit: DelayUnit,
    sample_rate: f32,
) -> Element<'static, Message> {
    let def = PARAMS[id.as_index()];
    let (value, max, default, step, value_text) = match unit {
        DelayUnit::Samples => (
            samples,
            def.max as f32,
            def.default as f32,
            def.step as f32,
            format!("{samples:.0}"),
        ),
        DelayUnit::Milliseconds => {
            let milliseconds = samples_to_milliseconds(samples, sample_rate);
            (
                milliseconds,
                MAX_DELAY_SAMPLES as f32 * 1_000.0 / sample_rate.max(1.0),
                samples_to_milliseconds(def.default as f32, sample_rate),
                0.01,
                if milliseconds < 10.0 {
                    format!("{milliseconds:.2}")
                } else {
                    format!("{milliseconds:.1}")
                },
            )
        }
    };
    maolan_widgets::knob::knob(
        Knob {
            label: label.to_string(),
            value,
            range: 0.0..=max,
            default,
            step,
            value_text,
            assigned: false,
        },
        move |value| Message::SetParam(id, value),
        Message::ReleaseParam(id),
    )
}

fn samples_to_milliseconds(samples: f32, sample_rate: f32) -> f32 {
    samples * 1_000.0 / sample_rate.max(1.0)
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
        String::from("Maolan Lag")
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
        crate::lag::gui::parent_from_window(window, api)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::clap_harness::SharedBase;

    #[test]
    fn millisecond_edits_are_stored_as_samples() {
        let shared = Arc::new(SharedState::default());
        shared.set_sample_rate(48_000.0);
        let (mut state, _) = init(shared.clone());
        let _ = update(&mut state, Message::SetUnit(1));
        let _ = update(&mut state, Message::SetParam(ParamId::Left, 10.0));
        assert_eq!(shared.params.get(ParamId::Left), 480.0);
        assert_eq!(samples_to_milliseconds(480.0, 48_000.0), 10.0);
    }
}
