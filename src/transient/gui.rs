use std::{
    ffi::CStr,
    sync::{Arc, atomic::Ordering},
    thread,
    time::Duration,
};

use maolan_baseview::iced::{
    Alignment, Color, Element, Length, Task, Theme,
    alignment::{Horizontal, Vertical},
    widget::{column, container, row, text},
};
#[cfg(target_os = "macos")]
use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
use maolan_clap::ffi::CLAP_WINDOW_API_WIN32;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
use maolan_clap::ffi::CLAP_WINDOW_API_X11;
use maolan_widgets::knob::Knob;
use maolan_widgets::multi_toggler::horizontal_multi_toggler;
use maolan_widgets::vertical_slider::{VerticalSlider, vertical_slider};
use maolan_widgets::vertical_ticks::vertical_ticks;
use maolan_widgets::vu_meter::vu_meter;
use raw_window_handle::RawWindowHandle;
use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle};

use crate::{
    common::{
        preset::{self, PresetProvider, PresetUi},
        spectrum::{
            DEFAULT_SPECTRUM_BINS, SPECTRUM_FLOOR_DB, SpectralAnalyzerWidget, SpectrumMarker,
            SpectrumThresholdCurve,
        },
    },
    transient::{
        dsp::MAX_BANDS,
        params::{PARAMS, ParamId},
        plugin::SharedState,
    },
};

pub const EDITOR_WIDTH: u32 = 1024;
pub const EDITOR_HEIGHT: u32 = 620;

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
    SetParam(ParamId, f32),
    ReleaseParam(ParamId),
    SetBandOn(usize, bool),
    SelectBand(usize),
    StartBandParam(usize, ParamId),
    DragBandParam(usize, ParamId, f32),
    ReleaseBandParam(ParamId),
    CreateBand(f32),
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
    active_gestures: Vec<bool>,
    spectrum_db: [[f32; DEFAULT_SPECTRUM_BINS]; 2],
    selected_band: usize,
    preset_ui: PresetUi,
}

fn init(shared: Arc<SharedState>) -> (State, Task<Message>) {
    (
        State {
            shared,
            active_gestures: vec![false; ParamId::COUNT],
            spectrum_db: [[SPECTRUM_FLOOR_DB; DEFAULT_SPECTRUM_BINS]; 2],
            selected_band: 0,
            preset_ui: PresetUi::new(SharedState::DIR_NAME),
        },
        next_ui_tick_task(),
    )
}

fn next_ui_tick_task() -> Task<Message> {
    Task::perform(
        async move {
            thread::sleep(Duration::from_millis(33));
        },
        |_| Message::UiTick,
    )
}

fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::SetParam(id, value) => {
            let index = id.as_index();
            if !state.active_gestures[index] {
                state.active_gestures[index] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state.shared.set_param_outbound_only(id, value as f64);
        }
        Message::ReleaseParam(id) => {
            let index = id.as_index();
            if state.active_gestures[index] {
                state.active_gestures[index] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::SetBandOn(band, on) => {
            let id = ParamId::band_on(band);
            state.shared.mark_gesture_begin_pending(id);
            state
                .shared
                .set_param_outbound_only(id, if on { 1.0 } else { 0.0 });
            state.shared.mark_gesture_end_pending(id);
        }
        Message::SelectBand(band) => {
            state.selected_band = band.min(active_band_count(&state.shared).saturating_sub(1));
        }
        Message::StartBandParam(band, id) => {
            state.selected_band = band.min(active_band_count(&state.shared).saturating_sub(1));
            begin_band_gesture(state, id);
        }
        Message::DragBandParam(band, id, delta) => {
            state.selected_band = band.min(active_band_count(&state.shared).saturating_sub(1));
            begin_band_gesture(state, id);
            let def = PARAMS[id.as_index()];
            let value = (state.shared.params.get(id) + f64::from(delta)).clamp(def.min, def.max);
            state.shared.set_param_outbound_only(id, value);
        }
        Message::ReleaseBandParam(id) => {
            let index = id.as_index();
            if state.active_gestures[index] {
                state.active_gestures[index] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::CreateBand(freq) => {
            let count = active_band_count(&state.shared);
            if count < MAX_BANDS {
                let mut splits = active_splits(&state.shared);
                splits.push(freq.clamp(20.0, 20_000.0));
                splits.sort_by(|a, b| a.total_cmp(b));
                for (index, split) in splits.iter().copied().enumerate() {
                    set_discrete(state, ParamId::split(index), f64::from(split));
                }
                set_discrete(state, ParamId::BandCount, (count + 1) as f64);
                state.selected_band = splits
                    .iter()
                    .position(|split| (*split - freq).abs() < 1.0)
                    .map(|index| index + 1)
                    .unwrap_or(count)
                    .min(MAX_BANDS - 1);
            }
        }
        Message::UiTick => {
            state.spectrum_db = state.shared.spectrum_db();
            state.selected_band = state
                .selected_band
                .min(active_band_count(&state.shared).saturating_sub(1));
            return next_ui_tick_task();
        }
        Message::Preset(msg) => {
            preset::update(&mut state.preset_ui, msg, state.shared.as_ref());
        }
    }
    Task::none()
}

fn begin_band_gesture(state: &mut State, id: ParamId) {
    let index = id.as_index();
    if !state.active_gestures[index] {
        state.active_gestures[index] = true;
        state.shared.mark_gesture_begin_pending(id);
    }
}

fn set_discrete(state: &State, id: ParamId, value: f64) {
    state.shared.mark_gesture_begin_pending(id);
    state.shared.set_param_outbound_only(id, value);
    state.shared.mark_gesture_end_pending(id);
}

fn view(state: &State) -> Element<'_, Message> {
    let p = |id: ParamId| state.shared.params.get(id) as f32;
    let band_count = active_band_count(&state.shared);
    let splits = active_splits(&state.shared);
    let analyzer = SpectralAnalyzerWidget::new(
        state.spectrum_db,
        state.shared.channels.load(Ordering::Acquire) >= 2,
    )
    .with_db_range(-90.0, 20.0)
    .with_db_labels(false)
    .with_threshold_curves(transient_curves(
        &splits,
        band_count,
        state.shared.sample_rate() as f32,
        std::array::from_fn(|band| p(ParamId::band_range(band))),
        std::array::from_fn(|band| p(ParamId::band_sensitivity(band))),
        state.selected_band,
    ))
    .with_spectrum_markers(
        (0..band_count.saturating_sub(1))
            .map(|index| {
                let id = ParamId::split(index);
                SpectrumMarker::draggable(
                    splits[index],
                    move |freq| Message::SetParam(id, freq),
                    Message::ReleaseParam(id),
                )
            })
            .collect(),
    )
    .on_double_click(|freq, _db| Message::CreateBand(freq))
    .view_fill();

    let channels = if state.shared.channels.load(Ordering::Acquire) >= 2 {
        2
    } else {
        1
    };
    let display_row = row![
        vu_meter(channels, state.shared.input_levels_db()),
        vertical_ticks(),
        analyzer,
        vertical_ticks(),
        gain_slider(ParamId::OutputGain, p(ParamId::OutputGain)),
        vu_meter(channels, state.shared.output_levels_db()),
    ]
    .spacing(8)
    .height(Length::Fill)
    .align_y(Alignment::Center);

    let master = row![
        text("Master").size(16),
        knob("Range", ParamId::MasterRange, p(ParamId::MasterRange)),
        knob(
            "Sensitivity",
            ParamId::MasterSensitivity,
            p(ParamId::MasterSensitivity),
        ),
        knob("Duration", ParamId::Duration, p(ParamId::Duration)),
        knob("Release", ParamId::Release, p(ParamId::Release)),
    ]
    .spacing(12)
    .align_y(Alignment::Center);

    let content = column![
        preset::bar(&state.preset_ui),
        display_row,
        band_strip(state),
        master,
    ]
    .spacing(12)
    .align_x(Alignment::Start);

    container(content)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Left)
        .align_y(Vertical::Top)
        .into()
}

fn active_band_count(shared: &SharedState) -> usize {
    shared
        .params
        .get(ParamId::BandCount)
        .round()
        .clamp(1.0, MAX_BANDS as f64) as usize
}

fn active_splits(shared: &SharedState) -> Vec<f32> {
    let mut splits: Vec<f32> = (0..active_band_count(shared).saturating_sub(1))
        .map(|index| shared.params.get(ParamId::split(index)) as f32)
        .collect();
    splits.sort_by(|a, b| a.total_cmp(b));
    splits
}

fn band_strip(state: &State) -> Element<'_, Message> {
    let band = state
        .selected_band
        .min(active_band_count(&state.shared).saturating_sub(1));
    let p = |id: ParamId| state.shared.params.get(id) as f32;
    container(
        row![
            horizontal_multi_toggler(
                ["Off", "On"],
                usize::from(state.shared.params.get_bool(ParamId::band_on(band))),
                move |index| Message::SetBandOn(band, index == 1),
            )
            .label_extent(40.0),
            knob(
                "Range",
                ParamId::band_range(band),
                p(ParamId::band_range(band))
            ),
            knob(
                "Sensitivity",
                ParamId::band_sensitivity(band),
                p(ParamId::band_sensitivity(band)),
            ),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
    )
    .padding(4)
    .width(Length::Fill)
    .into()
}

fn transient_curves(
    splits: &[f32],
    band_count: usize,
    sample_rate: f32,
    ranges: [f32; MAX_BANDS],
    sensitivities: [f32; MAX_BANDS],
    selected_band: usize,
) -> Vec<SpectrumThresholdCurve<Message>> {
    let range_points = contour_points(splits, band_count, sample_rate, &ranges);
    let sensitivity_points = contour_points(splits, band_count, sample_rate, &sensitivities);
    vec![
        band_curve(
            range_points,
            splits,
            band_count,
            Color::from_rgba(1.0, 0.83, 0.10, 0.85),
            ParamId::band_range,
            selected_band,
        ),
        band_curve(
            sensitivity_points,
            splits,
            band_count,
            Color::from_rgba(0.18, 0.76, 0.95, 0.85),
            ParamId::band_sensitivity,
            selected_band,
        ),
    ]
}

fn band_curve(
    points: Vec<(f32, f32)>,
    splits: &[f32],
    band_count: usize,
    color: Color,
    param_for_band: fn(usize) -> ParamId,
    selected_band: usize,
) -> SpectrumThresholdCurve<Message> {
    let select_splits = splits.to_vec();
    let drag_splits = splits.to_vec();
    let release_splits = splits.to_vec();
    SpectrumThresholdCurve {
        points,
        selected: true,
        color: Some(color),
        selected_color: Some(color),
        width: 1.0,
        selected_width: 2.0,
        selected_band: Some(selected_band.min(band_count - 1)),
        band_splits: splits.to_vec(),
        on_select: None,
        on_select_at: Some(Arc::new(move |freq| {
            Message::SelectBand(band_for_freq(freq, &select_splits).min(band_count - 1))
        })),
        on_drag_db: None,
        on_drag_db_at: Some(Arc::new(move |freq, delta| {
            let band = band_for_freq(freq, &drag_splits).min(band_count - 1);
            Message::DragBandParam(band, param_for_band(band), delta)
        })),
        on_double_click_at: None,
        on_release: None,
        on_release_at: Some(Arc::new(move |freq| {
            let band = band_for_freq(freq, &release_splits).min(band_count - 1);
            Message::ReleaseBandParam(param_for_band(band))
        })),
        on_middle_select_at: None,
        on_middle_drag_db_at: None,
        on_middle_release_at: None,
        on_right_select_at: None,
        on_right_drag_db_at: None,
        on_right_release_at: None,
    }
}

fn contour_points(
    splits: &[f32],
    band_count: usize,
    sample_rate: f32,
    values: &[f32; MAX_BANDS],
) -> Vec<(f32, f32)> {
    const POINTS: usize = 192;
    (0..POINTS)
        .map(|point| {
            let t = point as f32 / (POINTS - 1) as f32;
            let freq = 20.0 * (1_000.0_f32).powf(t);
            let value = blended_band_value(freq, splits, band_count, sample_rate, values);
            (freq, value)
        })
        .collect()
}

fn blended_band_value(
    freq: f32,
    splits: &[f32],
    band_count: usize,
    sample_rate: f32,
    values: &[f32; MAX_BANDS],
) -> f32 {
    let mut weighted_sum = 0.0;
    let mut total_weight = 0.0;
    for (band, value) in values.iter().copied().enumerate().take(band_count) {
        let weight = detector_band_magnitude(band, freq, splits, sample_rate).powi(2);
        weighted_sum += value * weight;
        total_weight += weight;
    }
    if total_weight > 1.0e-9 {
        weighted_sum / total_weight
    } else {
        values[band_for_freq(freq, splits).min(band_count.saturating_sub(1))]
    }
}

fn band_for_freq(freq: f32, splits: &[f32]) -> usize {
    splits.iter().take_while(|split| freq >= **split).count()
}

fn detector_band_magnitude(band: usize, freq: f32, splits: &[f32], sample_rate: f32) -> f32 {
    let mut response = 1.0;
    for split in splits.iter().take(band) {
        response *= lr4_highpass_magnitude(freq, *split, sample_rate);
    }
    if let Some(split) = splits.get(band) {
        response *= lr4_lowpass_magnitude(freq, *split, sample_rate);
    }
    response
}

fn lr4_lowpass_magnitude(freq: f32, cutoff: f32, sample_rate: f32) -> f32 {
    let magnitude = BiquadCoeffs::new(cutoff, sample_rate, false).magnitude(freq, sample_rate);
    magnitude * magnitude
}

fn lr4_highpass_magnitude(freq: f32, cutoff: f32, sample_rate: f32) -> f32 {
    let magnitude = BiquadCoeffs::new(cutoff, sample_rate, true).magnitude(freq, sample_rate);
    magnitude * magnitude
}

struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    fn new(cutoff_hz: f32, sample_rate: f32, highpass: bool) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate;
        let cw = w0.cos();
        let alpha = w0.sin() / 2.0_f32.sqrt();
        let a0 = 1.0 + alpha;
        let (b0, b1, b2) = if highpass {
            ((1.0 + cw) * 0.5, -(1.0 + cw), (1.0 + cw) * 0.5)
        } else {
            ((1.0 - cw) * 0.5, 1.0 - cw, (1.0 - cw) * 0.5)
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: -2.0 * cw / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    fn magnitude(&self, freq: f32, sample_rate: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * freq / sample_rate;
        let (sin_w, cos_w) = w.sin_cos();
        let (sin_2w, cos_2w) = (2.0 * w).sin_cos();
        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -self.b1 * sin_w - self.b2 * sin_2w;
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -self.a1 * sin_w - self.a2 * sin_2w;
        (num_re * num_re + num_im * num_im).sqrt()
            / (den_re * den_re + den_im * den_im).sqrt().max(1.0e-12)
    }
}

fn gain_slider(id: ParamId, value: f32) -> Element<'static, Message> {
    let def = PARAMS[id.as_index()];
    vertical_slider(
        VerticalSlider {
            value,
            range: def.min as f32..=def.max as f32,
            default: def.default as f32,
            step: 0.1,
            value_text: format!("{value:.1} dB"),
        },
        move |value| Message::SetParam(id, value),
        Message::ReleaseParam(id),
    )
}

fn knob(label: impl Into<String>, id: ParamId, value: f32) -> Element<'static, Message> {
    let def = PARAMS[id.as_index()];
    let value_text = match id {
        ParamId::MasterRange
        | ParamId::OutputGain
        | ParamId::Band1Range
        | ParamId::Band2Range
        | ParamId::Band3Range
        | ParamId::Band4Range => format!("{value:.1} dB"),
        ParamId::Split1 | ParamId::Split2 | ParamId::Split3 => format!("{value:.0} Hz"),
        ParamId::Duration | ParamId::Release if value.abs() < 10.0 => format!("{value:.2} ms"),
        ParamId::Duration | ParamId::Release => format!("{value:.0} ms"),
        _ => format!("{value:.1}"),
    };
    maolan_widgets::knob::knob(
        Knob {
            label: label.into(),
            value,
            range: def.min as f32..=def.max as f32,
            default: def.default as f32,
            step: def.step as f32,
            value_text,
            assigned: false,
        },
        move |value| Message::SetParam(id, value),
        Message::ReleaseParam(id),
    )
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
        String::from("Maolan Transient")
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
        crate::transient::gui::parent_from_window(window, api)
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

    fn state() -> State {
        State {
            shared: Arc::new(SharedState::default()),
            active_gestures: vec![false; ParamId::COUNT],
            spectrum_db: [[SPECTRUM_FLOOR_DB; DEFAULT_SPECTRUM_BINS]; 2],
            selected_band: 0,
            preset_ui: PresetUi::new(SharedState::DIR_NAME),
        }
    }

    #[test]
    fn double_click_creates_sorted_bands_up_to_limit() {
        let mut state = state();
        let _ = update(&mut state, Message::CreateBand(2_000.0));
        let _ = update(&mut state, Message::CreateBand(200.0));
        let _ = update(&mut state, Message::CreateBand(8_000.0));
        let _ = update(&mut state, Message::CreateBand(500.0));
        assert_eq!(state.shared.params.get(ParamId::BandCount), 5.0);
        assert_eq!(
            active_splits(&state.shared),
            [200.0, 500.0, 2_000.0, 8_000.0]
        );
        assert_eq!(state.selected_band, 2);
        for band in 5..MAX_BANDS {
            let _ = update(&mut state, Message::CreateBand(500.0 * (band + 1) as f32));
        }
        assert_eq!(state.shared.params.get(ParamId::BandCount), 32.0);
        assert_eq!(state.selected_band, MAX_BANDS - 1);
        let _ = update(&mut state, Message::CreateBand(1_000.0));
        assert_eq!(state.shared.params.get(ParamId::BandCount), 32.0);
    }

    #[test]
    fn contours_use_actual_parameter_values() {
        let curves = transient_curves(&[], 1, 48_000.0, [-12.0; MAX_BANDS], [4.0; MAX_BANDS], 0);
        assert_eq!(curves.len(), 2);
        assert!(curves[0].points.iter().all(|(_, db)| *db == -12.0));
        assert!(curves[1].points.iter().all(|(_, db)| *db == 4.0));
    }

    #[test]
    fn band_toggle_does_not_change_band_count() {
        let mut state = state();
        let _ = update(&mut state, Message::CreateBand(500.0));
        let _ = update(&mut state, Message::SetBandOn(1, false));
        assert!(!state.shared.params.get_bool(ParamId::Band2On));
        assert_eq!(state.shared.params.get(ParamId::BandCount), 2.0);
    }
}
