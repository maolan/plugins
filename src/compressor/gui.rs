use std::{
    ffi::CStr,
    sync::{Arc, atomic::Ordering},
    thread,
    time::Duration,
};

use maolan_widgets::vertical_ticks::vertical_ticks;
use maolan_widgets::vu_meter::vu_meter;

use crate::common::{
    bus,
    instances::{self, InstanceState},
    preset::{self, PresetProvider, PresetUi},
    remote,
    spectrum::{
        DEFAULT_SPECTRUM_BINS, SPECTRUM_FLOOR_DB, SpectralAnalyzerWidget, SpectrumMarker,
        SpectrumThresholdCurve, display_range_bounds,
    },
};

use maolan_baseview::iced::{
    Alignment, Color, Element, Length, Task, Theme,
    alignment::{Horizontal, Vertical},
    widget::{checkbox, column, container, row},
};
#[cfg(target_os = "macos")]
use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
use maolan_clap::ffi::CLAP_WINDOW_API_WIN32;
#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
use maolan_clap::ffi::CLAP_WINDOW_API_X11;
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
))]
use raw_window_handle::RawWindowHandle;
use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle};

use crate::compressor::{
    dsp::MAX_BANDS,
    params::{PARAMS, ParamId},
    plugin::SharedState,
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
#[allow(clippy::enum_variant_names)]
pub enum Message {
    SetParam(ParamId, f32),
    SelectThresholdBand(usize),
    ResetGainBand(usize),
    StartThresholdBand(usize),
    ResetThresholdBand(usize),
    DragThresholdBand(usize, f32),
    ReleaseThresholdBand(usize),
    StartRangeBand(usize),
    DragRangeBand(usize, f32),
    ReleaseRangeBand(usize),
    StartGainBand(usize),
    DragGainBand(usize, f32),
    ReleaseGainBand(usize),
    CreateBand(f32),
    DeleteBand,
    ReleaseParam(ParamId),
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
    active_gestures: Vec<bool>,

    eq_peers: Vec<bus::PluginSharedData>,
    compressor_peer: Option<bus::PluginSharedData>,

    eq_band_freqs: Vec<f32>,
    spectrum_db: [[f32; DEFAULT_SPECTRUM_BINS]; 2],
    gain_reduction_db: Vec<f32>,
    selected_band: Option<usize>,

    last_registry_version: u64,
    instances: InstanceState,
    show_instances: bool,
    preset_ui: PresetUi,
}

impl Drop for State {
    fn drop(&mut self) {
        bus::remove_needs(bus::NEED_BANDS | bus::NEED_FFT | bus::NEED_GR | bus::NEED_HISTORY);
    }
}

fn init(shared: Arc<SharedState>) -> (State, Task<Message>) {
    bus::add_needs(bus::NEED_BANDS | bus::NEED_FFT | bus::NEED_GR | bus::NEED_HISTORY);
    let band_count = active_band_count(&shared);
    (
        State {
            instances: InstanceState::new(shared.own_slot(), bus::PluginType::Compressor),
            shared,
            active_gestures: vec![false; ParamId::COUNT],
            eq_peers: Vec::new(),
            compressor_peer: None,
            eq_band_freqs: Vec::new(),
            spectrum_db: [[SPECTRUM_FLOOR_DB; DEFAULT_SPECTRUM_BINS]; 2],
            gain_reduction_db: vec![0.0; band_count],
            selected_band: Some(0),
            last_registry_version: 0,
            show_instances: false,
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

fn select_band(state: &mut State, band: usize) {
    let band = band.min(active_band_count(&state.shared).saturating_sub(1));
    state.selected_band = Some(band);
    state.instances.set_band(band);
}

fn apply_param_transaction(state: &State, changes: &[(ParamId, f64)]) {
    for &(id, _) in changes {
        state.shared.mark_gesture_begin_pending(id);
    }
    for &(id, value) in changes {
        state.shared.set_param_outbound_only(id, value);
    }
    for &(id, _) in changes {
        state.shared.mark_gesture_end_pending(id);
    }
}

fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::SetParam(id, value) => {
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state.shared.set_param_outbound_only(id, value as f64);
        }
        Message::ReleaseParam(id) => {
            let idx = id.as_index();
            if state.active_gestures[idx] {
                state.active_gestures[idx] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::SelectThresholdBand(band) => {
            select_band(state, band);
        }
        Message::ResetGainBand(band) => {
            let band = band.min(active_band_count(&state.shared).saturating_sub(1));
            select_band(state, band);
            let id = makeup_param_for_band(band);
            state.shared.mark_gesture_begin_pending(id);
            state.shared.set_param_outbound_only(id, 0.0);
            state.shared.mark_gesture_end_pending(id);
        }
        Message::StartThresholdBand(band) => {
            select_band(state, band);
            let id = threshold_param_for_band(band);
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state
                .shared
                .set_param_outbound_only(id, PARAMS[idx].default);
        }
        Message::ResetThresholdBand(band) => {
            let band = band.min(active_band_count(&state.shared).saturating_sub(1));
            select_band(state, band);
            let id = threshold_param_for_band(band);
            state.shared.mark_gesture_begin_pending(id);
            state
                .shared
                .set_param_outbound_only(id, PARAMS[id.as_index()].default);
            state.shared.mark_gesture_end_pending(id);
        }
        Message::DragThresholdBand(band, delta_db) => {
            let id = threshold_param_for_band(band);
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            let (min, max) = display_range_bounds(state.instances.display_range_db());
            let value = (state.shared.params.get(id) + f64::from(delta_db))
                .clamp(f64::from(min), f64::from(max));
            state.shared.set_param_outbound_only(id, value);
        }
        Message::ReleaseThresholdBand(band) => {
            let id = threshold_param_for_band(band);
            let idx = id.as_index();
            if state.active_gestures[idx] {
                state.active_gestures[idx] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::StartRangeBand(band) => {
            select_band(state, band);
            let id = range_param_for_band(band);
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state.shared.set_param_outbound_only(id, 0.0);
        }
        Message::DragRangeBand(band, delta_db) => {
            let id = range_param_for_band(band);
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            let def = PARAMS[idx];
            let value = (state.shared.params.get(id) + f64::from(delta_db)).clamp(def.min, def.max);
            state.shared.set_param_outbound_only(id, value);
        }
        Message::ReleaseRangeBand(band) => {
            let id = range_param_for_band(band);
            let idx = id.as_index();
            if state.active_gestures[idx] {
                state.active_gestures[idx] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::StartGainBand(band) => {
            select_band(state, band);
            let id = makeup_param_for_band(band);
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            state.shared.set_param_outbound_only(id, 0.0);
        }
        Message::DragGainBand(band, delta_db) => {
            let id = makeup_param_for_band(band);
            let idx = id.as_index();
            if !state.active_gestures[idx] {
                state.active_gestures[idx] = true;
                state.shared.mark_gesture_begin_pending(id);
            }
            let def = PARAMS[idx];
            let value = (state.shared.params.get(id) + f64::from(delta_db)).clamp(def.min, def.max);
            state.shared.set_param_outbound_only(id, value);
        }
        Message::ReleaseGainBand(band) => {
            let id = makeup_param_for_band(band);
            let idx = id.as_index();
            if state.active_gestures[idx] {
                state.active_gestures[idx] = false;
                state.shared.mark_gesture_end_pending(id);
            }
        }
        Message::CreateBand(freq) => {
            let band_count = active_band_count(&state.shared);
            if band_count < MAX_BANDS {
                let mut splits = active_splits(&state.shared);
                splits.push(freq.clamp(20.0, 20_000.0));
                splits.sort_by(|a, b| a.total_cmp(b));
                let mut changes: Vec<(ParamId, f64)> = splits
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(index, split)| (split_param_for_index(index), f64::from(split)))
                    .collect();
                changes.push((ParamId::BandCount, (band_count + 1) as f64));
                if band_count + 1 > 4 {
                    changes.push((ParamId::Topology, 1.0));
                }
                apply_param_transaction(state, &changes);
                let selected = splits
                    .iter()
                    .position(|split| (*split - freq).abs() < 1.0)
                    .map(|index| index + 1)
                    .unwrap_or(band_count)
                    .min(MAX_BANDS - 1);
                select_band(state, selected);
            }
        }
        Message::DeleteBand => {
            let band_count = active_band_count(&state.shared);
            if band_count > 1 {
                let deleted = state.selected_band.unwrap_or(0).min(band_count - 1);
                let new_count = band_count - 1;
                let mut splits = active_splits(&state.shared);
                if deleted < splits.len() {
                    splits.remove(deleted);
                } else {
                    splits.pop();
                }
                let mut changes: Vec<(ParamId, f64)> = splits
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(index, split)| (split_param_for_index(index), f64::from(split)))
                    .collect();
                for band in deleted..new_count {
                    let source = band + 1;
                    for (index, id) in band_param_ids(band).into_iter().enumerate() {
                        let value = if source < band_count {
                            state.shared.params.get(band_param_ids(source)[index])
                        } else {
                            PARAMS[id.as_index()].default
                        };
                        changes.push((id, value));
                    }
                }
                changes.push((ParamId::BandCount, new_count as f64));
                apply_param_transaction(state, &changes);
                state.gain_reduction_db.resize(new_count, 0.0);
                select_band(state, deleted.min(new_count - 1));
            }
        }
        Message::Instances(message) => {
            if let instances::Message::DeleteBand(slot) = &message
                && *slot == state.shared.own_slot()
            {
                let task = update(state, Message::DeleteBand);
                state
                    .instances
                    .sync_own_parameters(remote::parameter_snapshot(state.shared.as_ref()));
                return task;
            }
            if let instances::Message::CreateBand(slot, freq, _) = &message
                && *slot == state.shared.own_slot()
            {
                let task = update(state, Message::CreateBand(*freq));
                state
                    .instances
                    .sync_own_parameters(remote::parameter_snapshot(state.shared.as_ref()));
                return task;
            }
            if let instances::Message::SelectInstanceBand(slot, band) = &message
                && *slot == state.shared.own_slot()
            {
                state.instances.select(*slot);
                return update(state, Message::SelectThresholdBand(*band));
            }
            if let instances::Message::DragCompressorCurve(slot, band, kind, delta_db) = &message
                && *slot == state.shared.own_slot()
            {
                let message = match kind {
                    instances::CompressorCurveKind::Makeup => {
                        Message::DragGainBand(*band, *delta_db)
                    }
                    instances::CompressorCurveKind::Range => {
                        Message::DragRangeBand(*band, *delta_db)
                    }
                    instances::CompressorCurveKind::Threshold => {
                        Message::DragThresholdBand(*band, *delta_db)
                    }
                };
                let task = update(state, message);
                state
                    .instances
                    .sync_own_parameters(remote::parameter_snapshot(state.shared.as_ref()));
                return task;
            }
            if let instances::Message::SetCompressorSplit(slot, split, freq) = &message
                && *slot == state.shared.own_slot()
            {
                let task = update(state, Message::SetParam(ParamId::split(*split), *freq));
                state
                    .instances
                    .sync_own_parameters(remote::parameter_snapshot(state.shared.as_ref()));
                return task;
            }
            if let instances::Message::ResetCompressorMakeup(slot, band) = &message
                && *slot == state.shared.own_slot()
            {
                let task = update(state, Message::ResetGainBand(*band));
                state
                    .instances
                    .sync_own_parameters(remote::parameter_snapshot(state.shared.as_ref()));
                return task;
            }
            if let instances::Message::SelectBand(band) = &message {
                state.selected_band = Some(*band);
            }
            if let instances::Message::SetParam(index, value) = &message
                && state.instances.selected_slot() == state.shared.own_slot()
                && let Some(id) = ParamId::from_raw(*index as u32)
            {
                state.shared.set_param_outbound_only(id, f64::from(*value));
            }
            instances::update(&mut state.instances, message);
        }
        Message::ToggleInstances => {
            state.show_instances = !state.show_instances;
            if !state.show_instances {
                state.instances.select(state.shared.own_slot());
            }
        }
        Message::UiTick => {
            state.instances.refresh();
            state.instances.set_sample_rate(state.shared.sample_rate());
            state
                .instances
                .sync_own_parameters(remote::parameter_snapshot(state.shared.as_ref()));
            state.spectrum_db = state.shared.spectrum_db();
            let version = bus::registry_version();
            if version != state.last_registry_version {
                state.eq_peers = bus::discover(|p| p.plugin_type == bus::PluginType::Eq);
                let own_slot = state.shared.own_slot();
                state.compressor_peer = bus::discover(|p| {
                    p.plugin_type == bus::PluginType::Compressor && p.slot_index() == own_slot
                })
                .into_iter()
                .next();
                state.last_registry_version = version;
            }

            let mut freqs = Vec::new();
            let mut bands = bus::EqBands::default();
            for peer in &state.eq_peers {
                if let Some(slot) = peer.bands_slot()
                    && slot.read(&mut bands)
                {
                    for band in bands.bands.iter().take(bands.len.min(bands.bands.len())) {
                        if band.on {
                            freqs.push(band.freq);
                        }
                    }
                }
            }
            freqs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            freqs.dedup_by(|a, b| (*a - *b).abs() < 5.0);
            state.eq_band_freqs = freqs;

            if let Some(peer) = &state.compressor_peer
                && let Some(slot) = peer.gr_slot()
            {
                let mut gr = bus::CompressorGrData::default();
                if slot.read(&mut gr) {
                    state.gain_reduction_db.clear();
                    state.gain_reduction_db.extend(
                        gr.gr_db
                            .iter()
                            .take(gr.valid_bands.min(gr.gr_db.len()))
                            .copied(),
                    );
                }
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
    let p = |id: ParamId| state.shared.params.get(id) as f32;
    let _b = |id: ParamId| state.shared.params.get_bool(id);
    let band_count = active_band_count(&state.shared);
    let splits = active_splits(&state.shared);

    let analyzer = SpectralAnalyzerWidget::new(
        state.spectrum_db,
        state.shared.channels.load(Ordering::Acquire) >= 2,
    )
    .with_note_markers()
    .with_spectrum_markers(
        split_param_ids()[..band_count.saturating_sub(1)]
            .iter()
            .enumerate()
            .map(|(index, &id)| {
                SpectrumMarker::draggable(
                    splits[index],
                    move |freq| Message::SetParam(id, freq),
                    Message::ReleaseParam(id),
                )
            })
            .collect(),
    )
    .with_threshold_curves(threshold_curves(ThresholdCurveParams {
        splits,
        band_count,
        input_gain_db: p(ParamId::InputGain),
        sc_boost: state.shared.params.get_enum(ParamId::ScBoost),
        sample_rate: state.shared.sample_rate(),
        thresholds: threshold_param_ids().map(&p),
        ranges: range_param_ids().map(&p),
        gains: makeup_param_ids().map(&p),
        gain_reduction_db: std::array::from_fn(|i| {
            state.gain_reduction_db.get(i).copied().unwrap_or(0.0)
        }),
        selected_band: state.selected_band,
    }))
    .with_display_range(state.instances.display_range_db())
    .with_gain_reduction(state.gain_reduction_db.clone())
    .on_double_click(|freq, _db| Message::CreateBand(freq))
    .on_delete(Message::DeleteBand)
    .view_fill();

    if !state.eq_band_freqs.is_empty() {
        let freq_text = state
            .eq_band_freqs
            .iter()
            .map(|f| format!("{f:.0} Hz"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = freq_text;
    }

    let meter_channels = if state.shared.channels.load(Ordering::Acquire) >= 2 {
        2
    } else {
        1
    };

    let main_display: Element<'_, Message> = if state.show_instances {
        instances::view(&state.instances).map(Message::Instances)
    } else {
        analyzer
    };
    let input_gain = instances::input_gain_slider(&state.instances).map(Message::Instances);
    let output_gain = instances::output_gain_slider(&state.instances).map(Message::Instances);
    let display_row = row![
        input_gain,
        vertical_ticks(),
        vu_meter(meter_channels, state.shared.input_levels_db()),
        main_display,
        vu_meter(meter_channels, state.shared.output_levels_db()),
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
    .spacing(12)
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
            container(instances::compressor_controls(&state.instances).map(Message::Instances))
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

fn active_band_count(shared: &SharedState) -> usize {
    shared
        .params
        .get(ParamId::BandCount)
        .round()
        .clamp(1.0, MAX_BANDS as f64) as usize
}

fn split_param_ids() -> [ParamId; MAX_BANDS - 1] {
    std::array::from_fn(ParamId::split)
}

fn threshold_param_ids() -> [ParamId; MAX_BANDS] {
    std::array::from_fn(ParamId::band_threshold)
}

fn range_param_ids() -> [ParamId; MAX_BANDS] {
    std::array::from_fn(ParamId::band_range)
}

fn makeup_param_ids() -> [ParamId; MAX_BANDS] {
    std::array::from_fn(ParamId::band_makeup)
}

fn split_param_for_index(index: usize) -> ParamId {
    split_param_ids()[index.min(MAX_BANDS - 2)]
}

fn active_splits(shared: &SharedState) -> Vec<f32> {
    let count = active_band_count(shared).saturating_sub(1);
    let mut splits: Vec<f32> = split_param_ids()[..count]
        .iter()
        .map(|&id| shared.params.get(id) as f32)
        .collect();
    splits.sort_by(|a, b| a.total_cmp(b));
    splits
}

fn threshold_param_for_band(band: usize) -> ParamId {
    threshold_param_ids()[band.min(MAX_BANDS - 1)]
}

fn range_param_for_band(band: usize) -> ParamId {
    range_param_ids()[band.min(MAX_BANDS - 1)]
}

fn makeup_param_for_band(band: usize) -> ParamId {
    makeup_param_ids()[band.min(MAX_BANDS - 1)]
}

pub(crate) fn band_param_ids(band: usize) -> [ParamId; 7] {
    [
        threshold_param_for_band(band),
        range_param_for_band(band),
        makeup_param_for_band(band),
        ParamId::band_ratio(band),
        ParamId::band_attack(band),
        ParamId::band_release(band),
        ParamId::band_knee(band),
    ]
}

pub(crate) struct ThresholdCurveParams {
    pub(crate) splits: Vec<f32>,
    pub(crate) band_count: usize,
    pub(crate) input_gain_db: f32,
    pub(crate) sc_boost: u32,
    pub(crate) sample_rate: f32,
    pub(crate) thresholds: [f32; MAX_BANDS],
    pub(crate) ranges: [f32; MAX_BANDS],
    pub(crate) gains: [f32; MAX_BANDS],
    pub(crate) gain_reduction_db: [f32; MAX_BANDS],
    pub(crate) selected_band: Option<usize>,
}

#[derive(Clone)]
pub(crate) struct ThresholdCurvePoints {
    pub(crate) splits: Vec<f32>,
    pub(crate) gain: Vec<(f32, f32)>,
    pub(crate) range: Vec<(f32, f32)>,
    pub(crate) threshold: Vec<(f32, f32)>,
}

pub(crate) fn threshold_curve_points(params: &ThresholdCurveParams) -> ThresholdCurvePoints {
    const F_MIN: f32 = 20.0;
    const F_MAX: f32 = 20_000.0;
    const POINTS: usize = 192;

    let band_count = params.band_count.clamp(1, MAX_BANDS);
    let splits = sorted_splits(&params.splits, band_count);
    let threshold_values: [f32; MAX_BANDS] = std::array::from_fn(|band| {
        params.thresholds[band] - params.input_gain_db - sidechain_boost_db(params.sc_boost, band)
    });
    let range_values: [f32; MAX_BANDS] =
        std::array::from_fn(|band| params.gains[band] + params.ranges[band]);
    let live_gain_values: [f32; MAX_BANDS] = std::array::from_fn(|band| {
        params.gains[band]
            + live_range_offset_db(params.ranges[band], params.gain_reduction_db[band])
    });
    let mut gain = Vec::with_capacity(POINTS);
    let mut range = Vec::with_capacity(POINTS);
    let mut threshold = Vec::with_capacity(POINTS);
    for point in 0..POINTS {
        let t = point as f32 / (POINTS - 1) as f32;
        let freq = F_MIN * (F_MAX / F_MIN).powf(t);
        gain.push((
            freq,
            blended_threshold_db(
                freq,
                &splits,
                band_count,
                params.sample_rate,
                &live_gain_values,
            ),
        ));
        range.push((
            freq,
            blended_threshold_db(freq, &splits, band_count, params.sample_rate, &range_values),
        ));
        threshold.push((
            freq,
            blended_threshold_db(
                freq,
                &splits,
                band_count,
                params.sample_rate,
                &threshold_values,
            ),
        ));
    }
    ThresholdCurvePoints {
        splits,
        gain,
        range,
        threshold,
    }
}

fn threshold_curves(params: ThresholdCurveParams) -> Vec<SpectrumThresholdCurve<Message>> {
    let band_count = params.band_count.clamp(1, MAX_BANDS);
    let points = threshold_curve_points(&params);
    let splits = points.splits;
    let gain_points = points.gain;
    let range_points = points.range;
    let threshold_points = points.threshold;

    let select_splits = splits.clone();
    let drag_splits = splits.clone();
    let reset_splits = splits.clone();
    let release_splits = splits.clone();
    let threshold_middle_select_splits = splits.clone();
    let threshold_middle_drag_splits = splits.clone();
    let threshold_middle_release_splits = splits.clone();
    let threshold_right_select_splits = splits.clone();
    let threshold_right_drag_splits = splits.clone();
    let threshold_right_release_splits = splits.clone();
    let range_select_splits = splits.clone();
    let range_drag_splits = splits.clone();
    let range_release_splits = splits.clone();
    let gain_select_splits = splits.clone();
    let gain_drag_splits = splits.clone();
    let gain_release_splits = splits;
    let selected = params.selected_band.is_some();
    vec![
        SpectrumThresholdCurve {
            points: gain_points,
            selected,
            color: Some(Color::from_rgba(0.90, 0.93, 0.96, 0.90)),
            selected_color: Some(Color::from_rgba(0.90, 0.93, 0.96, 0.96)),
            width: 1.5,
            selected_width: 2.25,
            selected_band: params.selected_band,
            band_splits: params.splits.clone(),
            on_select: None,
            on_select_at: Some(Arc::new(move |freq| {
                Message::SelectThresholdBand(
                    band_for_freq(freq, &select_splits).min(band_count - 1),
                )
            })),
            on_drag_db: None,
            on_drag_db_at: Some(Arc::new(move |freq, delta_db| {
                Message::DragGainBand(
                    band_for_freq(freq, &drag_splits).min(band_count - 1),
                    delta_db,
                )
            })),
            on_double_click_at: Some(Arc::new(move |freq| {
                Message::ResetGainBand(band_for_freq(freq, &reset_splits).min(band_count - 1))
            })),
            on_release: None,
            on_release_at: Some(Arc::new(move |freq| {
                Message::ReleaseGainBand(band_for_freq(freq, &release_splits).min(band_count - 1))
            })),
            on_middle_select_at: Some(Arc::new(move |freq| {
                Message::StartRangeBand(
                    band_for_freq(freq, &threshold_middle_select_splits).min(band_count - 1),
                )
            })),
            on_middle_drag_db_at: Some(Arc::new(move |freq, delta_db| {
                Message::DragRangeBand(
                    band_for_freq(freq, &threshold_middle_drag_splits).min(band_count - 1),
                    delta_db,
                )
            })),
            on_middle_release_at: Some(Arc::new(move |freq| {
                Message::ReleaseRangeBand(
                    band_for_freq(freq, &threshold_middle_release_splits).min(band_count - 1),
                )
            })),
            on_right_select_at: Some(Arc::new(move |freq| {
                Message::StartThresholdBand(
                    band_for_freq(freq, &threshold_right_select_splits).min(band_count - 1),
                )
            })),
            on_right_drag_db_at: Some(Arc::new(move |freq, delta_db| {
                Message::DragThresholdBand(
                    band_for_freq(freq, &threshold_right_drag_splits).min(band_count - 1),
                    delta_db,
                )
            })),
            on_right_release_at: Some(Arc::new(move |freq| {
                Message::ReleaseThresholdBand(
                    band_for_freq(freq, &threshold_right_release_splits).min(band_count - 1),
                )
            })),
        },
        SpectrumThresholdCurve {
            points: range_points,
            selected,
            color: Some(Color::from_rgba(1.0, 0.83, 0.10, 0.30)),
            selected_color: Some(Color::from_rgba(1.0, 0.83, 0.10, 0.44)),
            width: 1.0,
            selected_width: 2.0,
            selected_band: params.selected_band,
            band_splits: params.splits.clone(),
            on_select: None,
            on_select_at: Some(Arc::new(move |freq| {
                Message::SelectThresholdBand(
                    band_for_freq(freq, &range_select_splits).min(band_count - 1),
                )
            })),
            on_drag_db: None,
            on_drag_db_at: Some(Arc::new(move |freq, delta_db| {
                Message::DragRangeBand(
                    band_for_freq(freq, &range_drag_splits).min(band_count - 1),
                    delta_db,
                )
            })),
            on_double_click_at: None,
            on_release: None,
            on_release_at: Some(Arc::new(move |freq| {
                Message::ReleaseRangeBand(
                    band_for_freq(freq, &range_release_splits).min(band_count - 1),
                )
            })),
            on_middle_select_at: None,
            on_middle_drag_db_at: None,
            on_middle_release_at: None,
            on_right_select_at: None,
            on_right_drag_db_at: None,
            on_right_release_at: None,
        },
        SpectrumThresholdCurve {
            points: threshold_points,
            selected,
            color: Some(Color::from_rgba(0.18, 0.76, 0.95, 0.34)),
            selected_color: Some(Color::from_rgba(0.18, 0.76, 0.95, 0.52)),
            width: 1.0,
            selected_width: 2.0,
            selected_band: params.selected_band,
            band_splits: params.splits.clone(),
            on_select: None,
            on_select_at: Some(Arc::new(move |freq| {
                Message::SelectThresholdBand(
                    band_for_freq(freq, &gain_select_splits).min(band_count - 1),
                )
            })),
            on_drag_db: None,
            on_drag_db_at: Some(Arc::new(move |freq, delta_db| {
                Message::DragThresholdBand(
                    band_for_freq(freq, &gain_drag_splits).min(band_count - 1),
                    delta_db,
                )
            })),
            on_double_click_at: None,
            on_release: None,
            on_release_at: Some(Arc::new(move |freq| {
                Message::ReleaseThresholdBand(
                    band_for_freq(freq, &gain_release_splits).min(band_count - 1),
                )
            })),
            on_middle_select_at: None,
            on_middle_drag_db_at: None,
            on_middle_release_at: None,
            on_right_select_at: None,
            on_right_drag_db_at: None,
            on_right_release_at: None,
        },
    ]
}

fn sorted_splits(splits: &[f32], band_count: usize) -> Vec<f32> {
    const F_MIN: f32 = 20.0;
    const F_MAX: f32 = 20_000.0;
    let mut splits: Vec<f32> = splits
        .iter()
        .take(band_count.saturating_sub(1))
        .map(|split| split.clamp(F_MIN, F_MAX))
        .collect();
    splits.sort_by(|a, b| a.total_cmp(b));
    splits
}

pub(crate) fn band_for_freq(freq: f32, splits: &[f32]) -> usize {
    splits.iter().take_while(|split| freq >= **split).count()
}

fn blended_threshold_db(
    freq: f32,
    splits: &[f32],
    band_count: usize,
    sample_rate: f32,
    thresholds: &[f32; MAX_BANDS],
) -> f32 {
    let mut weighted_sum = 0.0;
    let mut total_weight = 0.0;
    for (band, threshold) in thresholds.iter().copied().enumerate().take(band_count) {
        let weight = detector_band_magnitude(band, freq, splits, sample_rate).powi(2);
        weighted_sum += threshold * weight;
        total_weight += weight;
    }
    if total_weight > 1.0e-9 {
        weighted_sum / total_weight
    } else {
        thresholds[band_for_freq(freq, splits).min(band_count.saturating_sub(1))]
    }
}

fn live_range_offset_db(range_db: f32, gain_reduction_db: f32) -> f32 {
    let live_gain_db = -gain_reduction_db;
    if range_db > 0.0 {
        live_gain_db.clamp(0.0, range_db)
    } else if range_db < 0.0 {
        live_gain_db.clamp(range_db, 0.0)
    } else {
        0.0
    }
}

fn sidechain_boost_db(sc_boost: u32, band: usize) -> f32 {
    match sc_boost {
        1 if band == 0 => 3.0,
        2 if band <= 1 => 3.0,
        3 if band == 0 => 6.0,
        4 if band <= 1 => 6.0,
        _ => 0.0,
    }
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
    let biquad = BiquadCoeffs::lowpass(cutoff, sample_rate);
    let magnitude = biquad.magnitude(freq, sample_rate);
    magnitude * magnitude
}

fn lr4_highpass_magnitude(freq: f32, cutoff: f32, sample_rate: f32) -> f32 {
    let biquad = BiquadCoeffs::highpass(cutoff, sample_rate);
    let magnitude = biquad.magnitude(freq, sample_rate);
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
    fn lowpass(cutoff_hz: f32, sample_rate: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate;
        let cw = w0.cos();
        let sw = w0.sin();
        let alpha = sw / (2.0 * (1.0 / 2.0_f32.sqrt()));

        let b0 = (1.0 - cw) * 0.5;
        let b1 = 1.0 - cw;
        let b2 = (1.0 - cw) * 0.5;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cw;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn highpass(cutoff_hz: f32, sample_rate: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate;
        let cw = w0.cos();
        let sw = w0.sin();
        let alpha = sw / (2.0 * (1.0 / 2.0_f32.sqrt()));

        let b0 = (1.0 + cw) * 0.5;
        let b1 = -(1.0 + cw);
        let b2 = (1.0 + cw) * 0.5;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cw;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    fn magnitude(&self, freq: f32, sample_rate: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * freq / sample_rate;
        let cos_w = w.cos();
        let sin_w = w.sin();
        let cos_2w = (2.0 * w).cos();
        let sin_2w = (2.0 * w).sin();
        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -self.b1 * sin_w - self.b2 * sin_2w;
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -self.a1 * sin_w - self.a2 * sin_2w;
        let num_mag = (num_re * num_re + num_im * num_im).sqrt();
        let den_mag = (den_re * den_re + den_im * den_im).sqrt().max(1.0e-12);
        num_mag / den_mag
    }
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
        String::from("Maolan Compressor")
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
        crate::compressor::gui::parent_from_window(window, api)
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

    fn curve_for_thresholds(thresholds: [f32; MAX_BANDS]) -> Vec<(f32, f32)> {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds,
            ranges: [-6.0; MAX_BANDS],
            gains: [0.0; MAX_BANDS],
            gain_reduction_db: [0.0; MAX_BANDS],
            selected_band: Some(0),
        });
        assert_eq!(curves.len(), 3);
        curves[2].points.clone()
    }

    fn range_curve_for_values(
        thresholds: [f32; MAX_BANDS],
        ranges: [f32; MAX_BANDS],
    ) -> Vec<(f32, f32)> {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds,
            ranges,
            gains: [0.0; MAX_BANDS],
            gain_reduction_db: [0.0; MAX_BANDS],
            selected_band: Some(0),
        });
        assert_eq!(curves.len(), 3);
        curves[1].points.clone()
    }

    fn gain_curve_for_values(gains: [f32; MAX_BANDS]) -> Vec<(f32, f32)> {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds: [-10.0; MAX_BANDS],
            ranges: [-6.0; MAX_BANDS],
            gains,
            gain_reduction_db: [0.0; MAX_BANDS],
            selected_band: Some(0),
        });
        assert_eq!(curves.len(), 3);
        curves[0].points.clone()
    }

    #[test]
    fn equal_thresholds_draw_flat_contour() {
        let points = curve_for_thresholds([-10.5; MAX_BANDS]);
        for &(_, db) in &points {
            assert!(
                (db + 10.5).abs() < 1.0e-4,
                "expected flat -10.5 dB contour, got {db}"
            );
        }
    }

    #[test]
    fn threshold_ui_range_matches_analyzer_range() {
        assert_eq!(display_range_bounds(12.0), (-21.0, 12.0));
        assert_eq!(display_range_bounds(30.0), (-52.5, 30.0));
    }

    #[test]
    fn compressor_defaults_are_gain_threshold_range() {
        assert_eq!(PARAMS[ParamId::BandCount.as_index()].default, 1.0);
        for id in makeup_param_ids() {
            assert_eq!(PARAMS[id.as_index()].default, 0.0);
        }
        for id in threshold_param_ids() {
            assert_eq!(PARAMS[id.as_index()].default, -3.0);
        }
        for id in range_param_ids() {
            assert_eq!(PARAMS[id.as_index()].default, -12.0);
        }
    }

    #[test]
    fn middle_drag_range_starts_from_threshold() {
        let shared = Arc::new(SharedState::default());
        shared.set_param_outbound_only(ParamId::B1Range, -30.0);
        let (mut state, _task) = init(shared.clone());

        let _ = update(&mut state, Message::StartRangeBand(0));
        assert_eq!(state.selected_band, Some(0));
        assert_eq!(shared.params.get(ParamId::B1Range), 0.0);

        let _ = update(&mut state, Message::DragRangeBand(0, 4.0));
        assert_eq!(shared.params.get(ParamId::B1Range), 4.0);
    }

    #[test]
    fn right_drag_threshold_starts_from_default() {
        let shared = Arc::new(SharedState::default());
        shared.set_param_outbound_only(ParamId::B1Threshold, -18.0);
        let (mut state, _task) = init(shared.clone());

        let _ = update(&mut state, Message::StartThresholdBand(0));
        assert_eq!(state.selected_band, Some(0));
        assert_eq!(shared.params.get(ParamId::B1Threshold), -3.0);

        let _ = update(&mut state, Message::DragThresholdBand(0, -3.5));
        assert_eq!(shared.params.get(ParamId::B1Threshold), -6.5);
    }

    #[test]
    fn reset_gain_band_sets_makeup_to_zero() {
        let shared = Arc::new(SharedState::default());
        shared.set_param_outbound_only(ParamId::BandCount, 2.0);
        shared.set_param_outbound_only(ParamId::B2Makeup, 7.0);
        let (mut state, _task) = init(shared.clone());

        let _ = update(&mut state, Message::ResetGainBand(1));

        assert_eq!(state.selected_band, Some(1));
        assert_eq!(shared.params.get(ParamId::B2Makeup), 0.0);
    }

    #[test]
    fn reset_threshold_band_sets_threshold_to_default() {
        let shared = Arc::new(SharedState::default());
        shared.set_param_outbound_only(ParamId::BandCount, 2.0);
        shared.set_param_outbound_only(ParamId::B2Threshold, -18.0);
        let (mut state, _task) = init(shared.clone());

        let _ = update(&mut state, Message::ResetThresholdBand(1));

        assert_eq!(state.selected_band, Some(1));
        assert_eq!(shared.params.get(ParamId::B2Threshold), -3.0);
    }

    #[test]
    fn curve_selection_immediately_switches_shared_band_parameters() {
        let shared = Arc::new(SharedState::default());
        shared.set_param_outbound_only(ParamId::BandCount, 2.0);
        let (mut state, _task) = init(shared);
        let _ = update(
            &mut state,
            Message::Instances(instances::Message::SetParam(
                ParamId::BandCount.as_index(),
                2.0,
            )),
        );
        let _ = update(
            &mut state,
            Message::Instances(instances::Message::SetParam(
                ParamId::B1Threshold.as_index(),
                -24.0,
            )),
        );
        let _ = update(
            &mut state,
            Message::Instances(instances::Message::SetParam(
                ParamId::B2Threshold.as_index(),
                -6.0,
            )),
        );

        let _ = update(&mut state, Message::SelectThresholdBand(1));
        assert_eq!(state.instances.band(), 1);
        assert_eq!(state.instances.value(ParamId::B2Threshold.as_index()), -6.0);

        let _ = update(&mut state, Message::SelectThresholdBand(0));
        assert_eq!(state.instances.band(), 0);
        assert_eq!(
            state.instances.value(ParamId::B1Threshold.as_index()),
            -24.0
        );
    }

    #[test]
    fn normal_controls_read_selected_band_from_live_shared_parameters() {
        let shared = Arc::new(SharedState::default());
        shared.set_param_outbound_only(ParamId::BandCount, 2.0);
        shared.set_param_outbound_only(ParamId::B1Threshold, -24.0);
        shared.set_param_outbound_only(ParamId::B2Threshold, -6.0);
        let (mut state, _task) = init(shared);

        let _ = update(&mut state, Message::UiTick);
        let _ = update(&mut state, Message::SelectThresholdBand(1));
        assert_eq!(state.instances.value(ParamId::B2Threshold.as_index()), -6.0);

        let _ = update(&mut state, Message::SelectThresholdBand(0));
        assert_eq!(
            state.instances.value(ParamId::B1Threshold.as_index()),
            -24.0
        );

        let _ = update(
            &mut state,
            Message::Instances(instances::Message::SetParam(
                ParamId::B1Threshold.as_index(),
                -18.0,
            )),
        );
        assert_eq!(
            state.instances.value(ParamId::B1Threshold.as_index()),
            -18.0
        );
        assert_eq!(state.shared.params.get(ParamId::B1Threshold), -18.0);
        assert_eq!(state.shared.params.get(ParamId::B2Threshold), -6.0);
    }

    #[test]
    fn instance_double_click_updates_own_compressor_and_survives_ui_tick() {
        let shared = Arc::new(SharedState::default());
        shared.set_own_slot(u32::MAX);
        let (mut state, _task) = init(shared.clone());

        let _ = update(
            &mut state,
            Message::Instances(instances::Message::CreateBand(u32::MAX, 400.0, 0.0)),
        );

        assert_eq!(shared.params.get(ParamId::BandCount), 2.0);
        assert_eq!(shared.params.get(ParamId::Split1), 400.0);
        assert_eq!(state.selected_band, Some(1));
        assert_eq!(state.instances.band(), 1);

        let _ = update(&mut state, Message::UiTick);
        assert_eq!(state.instances.value(ParamId::BandCount.as_index()), 2.0);
        assert_eq!(state.instances.value(ParamId::Split1.as_index()), 400.0);
    }

    #[test]
    fn delete_band_removes_its_split_and_shifts_remaining_band_settings() {
        let shared = Arc::new(SharedState::default());
        for (id, value) in [
            (ParamId::BandCount, 3.0),
            (ParamId::Split1, 200.0),
            (ParamId::Split2, 500.0),
            (ParamId::B1Threshold, -10.0),
            (ParamId::B2Threshold, -20.0),
            (ParamId::B3Threshold, -30.0),
            (ParamId::B2Ratio, 6.0),
            (ParamId::B3Ratio, 8.0),
        ] {
            shared.set_param_outbound_only(id, value);
        }
        let (mut state, _task) = init(shared.clone());
        let _ = update(&mut state, Message::SelectThresholdBand(0));

        let _ = update(&mut state, Message::DeleteBand);

        assert_eq!(active_band_count(&shared), 2);
        assert_eq!(active_splits(&shared), vec![500.0]);
        assert_eq!(shared.params.get(ParamId::B1Threshold), -20.0);
        assert_eq!(shared.params.get(ParamId::B2Threshold), -30.0);
        assert_eq!(shared.params.get(ParamId::B1Ratio), 6.0);
        assert_eq!(shared.params.get(ParamId::B2Ratio), 8.0);
        assert_eq!(state.selected_band, Some(0));
    }

    #[test]
    fn deleting_the_last_compressor_band_keeps_one_band() {
        let shared = Arc::new(SharedState::default());
        let (mut state, _task) = init(shared.clone());

        let _ = update(&mut state, Message::DeleteBand);

        assert_eq!(active_band_count(&shared), 1);
        assert_eq!(state.selected_band, Some(0));
    }

    #[test]
    fn gain_curve_double_click_resets_clicked_band() {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds: [-10.0; MAX_BANDS],
            ranges: [-6.0; MAX_BANDS],
            gains: [0.0; MAX_BANDS],
            gain_reduction_db: [0.0; MAX_BANDS],
            selected_band: Some(0),
        });

        let reset = curves[0].on_double_click_at.as_ref().unwrap()(500.0);
        match reset {
            Message::ResetGainBand(band) => assert_eq!(band, 1),
            other => panic!("expected reset message, got {other:?}"),
        }
        assert!(curves[1].on_double_click_at.is_none());
        assert!(curves[2].on_double_click_at.is_none());
        let start_threshold = curves[0].on_right_select_at.as_ref().unwrap()(500.0);
        match start_threshold {
            Message::StartThresholdBand(band) => assert_eq!(band, 1),
            other => panic!("expected start threshold message, got {other:?}"),
        }
    }

    #[test]
    fn live_gain_contour_ducks_whole_band_toward_negative_range() {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds: [-10.0; MAX_BANDS],
            ranges: [-6.0; MAX_BANDS],
            gains: [0.0; MAX_BANDS],
            gain_reduction_db: [3.0; MAX_BANDS],
            selected_band: Some(0),
        });

        for &(_, db) in &curves[0].points {
            assert!(
                (db + 3.0).abs() < 1.0e-4,
                "expected live contour to duck to -3 dB, got {db}"
            );
        }
    }

    #[test]
    fn live_gain_contour_expands_whole_band_toward_positive_range() {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds: [-10.0; MAX_BANDS],
            ranges: [6.0; MAX_BANDS],
            gains: [0.0; MAX_BANDS],
            gain_reduction_db: [-4.0; MAX_BANDS],
            selected_band: Some(0),
        });

        for &(_, db) in &curves[0].points {
            assert!(
                (db - 4.0).abs() < 1.0e-4,
                "expected live contour to expand to +4 dB, got {db}"
            );
        }
    }

    #[test]
    fn live_gain_contour_clamps_to_configured_range() {
        let curves = threshold_curves(ThresholdCurveParams {
            splits: vec![200.0, 2000.0, 8000.0],
            band_count: 4,
            input_gain_db: 0.0,
            sc_boost: 0,
            sample_rate: 48_000.0,
            thresholds: [-10.0; MAX_BANDS],
            ranges: [-6.0; MAX_BANDS],
            gains: [0.0; MAX_BANDS],
            gain_reduction_db: [24.0; MAX_BANDS],
            selected_band: Some(0),
        });

        for &(_, db) in &curves[0].points {
            assert!(
                (db + 6.0).abs() < 1.0e-4,
                "expected live contour to clamp at -6 dB, got {db}"
            );
        }
    }

    #[test]
    fn range_contour_draws_gain_plus_range() {
        let points = range_curve_for_values([-10.0; MAX_BANDS], [-6.0; MAX_BANDS]);
        for &(_, db) in &points {
            assert!(
                (db + 6.0).abs() < 1.0e-4,
                "expected flat -6 dB range contour, got {db}"
            );
        }

        let points = range_curve_for_values([-10.0; MAX_BANDS], [4.0; MAX_BANDS]);
        for &(_, db) in &points {
            assert!(
                (db - 4.0).abs() < 1.0e-4,
                "expected flat +4 dB range contour, got {db}"
            );
        }
    }

    #[test]
    fn gain_contour_draws_makeup_gain() {
        let points = gain_curve_for_values([3.0; MAX_BANDS]);
        for &(_, db) in &points {
            assert!(
                (db - 3.0).abs() < 1.0e-4,
                "expected flat +3 dB gain contour, got {db}"
            );
        }

        let points = gain_curve_for_values([-5.5; MAX_BANDS]);
        for &(_, db) in &points {
            assert!(
                (db + 5.5).abs() < 1.0e-4,
                "expected flat -5.5 dB gain contour, got {db}"
            );
        }
    }

    #[test]
    fn different_thresholds_ease_across_split() {
        let points = curve_for_thresholds(std::array::from_fn(|band| {
            if band == 0 {
                -20.0
            } else if band < 4 {
                -8.0
            } else {
                0.0
            }
        }));
        let low = points
            .iter()
            .find(|(freq, _)| *freq > 90.0)
            .map(|(_, db)| *db)
            .unwrap();
        let split = points
            .iter()
            .find(|(freq, _)| *freq > 200.0)
            .map(|(_, db)| *db)
            .unwrap();
        let high = points
            .iter()
            .find(|(freq, _)| *freq > 500.0)
            .map(|(_, db)| *db)
            .unwrap();

        assert!(low < split && split < high);
        assert!(
            low < -14.0,
            "low band should stay near its threshold: {low}"
        );
        assert!(
            (-18.0..=-10.0).contains(&split),
            "split should be an eased blend, got {split}"
        );
        assert!(
            high > -10.0,
            "next band should ease toward its threshold: {high}"
        );
    }
}
