use std::{
    f32::consts::PI,
    ffi::{CStr, c_char, c_void},
    io::{Read, Write},
    ptr::null,
    sync::{
        Arc,
        atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering},
    },
};

use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
use maolan_clap::{
    events::{EventBuilder, InputEvents, OutputEvents, ParamValue},
    ffi::{
        CLAP_AUDIO_PORT_IS_MAIN, CLAP_AUDIO_PORTS_RESCAN_LIST, CLAP_CORE_EVENT_SPACE_ID,
        CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_GESTURE_BEGIN,
        CLAP_EVENT_PARAM_GESTURE_END, CLAP_EVENT_PARAM_VALUE, CLAP_EXT_AUDIO_PORTS, CLAP_EXT_GUI,
        CLAP_EXT_NOTE_NAME, CLAP_EXT_NOTE_PORTS, CLAP_EXT_PARAMS, CLAP_EXT_STATE, CLAP_EXT_TAIL,
        CLAP_INVALID_ID, CLAP_NOTE_DIALECT_MIDI, CLAP_PLUGIN_FEATURE_INSTRUMENT, CLAP_PORT_MONO,
        CLAP_PROCESS_CONTINUE, CLAP_VERSION, CLAP_WINDOW_API_WIN32, CLAP_WINDOW_API_X11,
        clap_audio_port_info, clap_event_header, clap_event_midi, clap_event_param_gesture,
        clap_gui_resize_hints, clap_host, clap_host_audio_ports, clap_host_gui,
        clap_host_note_name, clap_host_params, clap_host_state, clap_id, clap_istream,
        clap_note_name, clap_note_port_info, clap_ostream, clap_param_info, clap_plugin,
        clap_plugin_audio_ports, clap_plugin_descriptor, clap_plugin_gui, clap_plugin_note_name,
        clap_plugin_note_ports, clap_plugin_params, clap_plugin_state, clap_plugin_tail,
        clap_process_status, clap_window,
    },
    id::ClapId,
    process::Process,
    stream::{IStream, OStream},
};
use parking_lot::Mutex;
use portable_atomic::{AtomicF32, AtomicF64};

use maolan_widgets::consts::FADER_MIN_DB;

use crate::common::copy_str_to_array;
use crate::common::{bus, fft};
use crate::kick::{
    dsp::oscillator::Oscillator,
    dsp::{
        DistortionType, Envelope, FreqEnvMode, KickSynthesizer, LAYERS_PER_INSTRUMENT, NoiseType,
        Waveform, kick_filter_type, oscillator,
    },
    gui::GuiBridge,
    params::{
        INSTRUMENT_COUNT, ParamId, ParamStore, ParamType, param_name, param_type_def,
        sanitize_param_value,
    },
    state::{KitConfig, KitState},
};

const PLUGIN_ID: &[u8] = b"rs.maolan.kick\0";
const PLUGIN_NAME: &[u8] = b"Maolan Kick\0";
const PLUGIN_VENDOR: &[u8] = b"Maolan\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Percussive synthesizer CLAP plugin\0";

const FEATURE_INSTRUMENT: *const c_char = CLAP_PLUGIN_FEATURE_INSTRUMENT.as_ptr();

fn phase_degrees_to_radians(degrees: f32) -> f32 {
    degrees.clamp(0.0, 180.0) * PI / 180.0
}

struct SyncFeatureList([*const c_char; 2]);
unsafe impl Sync for SyncFeatureList {}

struct SyncDescriptor(clap_plugin_descriptor);
unsafe impl Sync for SyncDescriptor {}

static FEATURES: SyncFeatureList = SyncFeatureList([FEATURE_INSTRUMENT, null()]);

static DESCRIPTOR: SyncDescriptor = SyncDescriptor(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: PLUGIN_ID.as_ptr().cast(),
    name: PLUGIN_NAME.as_ptr().cast(),
    vendor: PLUGIN_VENDOR.as_ptr().cast(),
    url: PLUGIN_URL.as_ptr().cast(),
    manual_url: PLUGIN_URL.as_ptr().cast(),
    support_url: PLUGIN_URL.as_ptr().cast(),
    version: PLUGIN_VERSION.as_ptr().cast(),
    description: PLUGIN_DESCRIPTION.as_ptr().cast(),
    features: FEATURES.0.as_ptr(),
});

pub struct SharedState {
    pub params: ParamStore,
    pub kit: Mutex<crate::kick::dsp::Kit>,
    pub kit_version: AtomicU64,
    pub params_version: AtomicU64,
    pub instrument_clipboard: Mutex<Option<crate::kick::dsp::Instrument>>,
    sample_rate: AtomicF64,
    pending_param_notifications: Vec<AtomicU32>,
    pending_gesture_begin: Vec<AtomicU32>,
    pending_gesture_end: Vec<AtomicU32>,
    active_local_gestures: Vec<AtomicU32>,
    output_peak_db_l: AtomicF32,
    pub waveform_display: Mutex<(Vec<f32>, Vec<f32>)>,
    host: AtomicPtr<clap_host>,
    pub output_port_count: AtomicU32,
}

impl SharedState {
    pub fn new(host: *const clap_host) -> Self {
        let words = ParamId::COUNT.div_ceil(32);
        Self {
            params: ParamStore::default(),
            kit: Mutex::new(crate::kick::dsp::Kit::with_instruments(48000.0, 1)),
            kit_version: AtomicU64::new(0),
            params_version: AtomicU64::new(1),
            instrument_clipboard: Mutex::new(None),
            sample_rate: AtomicF64::new(48_000.0),
            pending_param_notifications: (0..words).map(|_| AtomicU32::new(0)).collect(),
            pending_gesture_begin: (0..words).map(|_| AtomicU32::new(0)).collect(),
            pending_gesture_end: (0..words).map(|_| AtomicU32::new(0)).collect(),
            active_local_gestures: (0..words).map(|_| AtomicU32::new(0)).collect(),
            output_peak_db_l: AtomicF32::new(-60.0),
            waveform_display: Mutex::new((Vec::new(), Vec::new())),
            host: AtomicPtr::new(host.cast_mut()),
            output_port_count: AtomicU32::new(1),
        }
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate.load(Ordering::Acquire) as f32
    }

    pub fn set_sample_rate(&self, sample_rate: f64) {
        self.sample_rate.store(sample_rate, Ordering::Release);
    }

    pub fn sync_output_port_count(&self) {
        self.output_port_count.store(1, Ordering::Release);
    }

    pub fn request_audio_ports_rescan(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(get_extension) = (*host).get_extension else {
                return;
            };
            let ext = get_extension(host, CLAP_EXT_AUDIO_PORTS.as_ptr());
            if ext.is_null() {
                return;
            }
            let audio_ports = &*(ext as *const clap_host_audio_ports);
            if let Some(rescan) = audio_ports.rescan {
                rescan(host, CLAP_AUDIO_PORTS_RESCAN_LIST);
            }
        }
    }

    pub fn set_param_internal(&self, id: ParamId, value: f64, notify_host: bool) {
        self.params.set(id, sanitize_param_value(id, value));
        self.bump_params_version();
        if matches!(
            id.param_type(),
            ParamType::MasterKeyMin | ParamType::MasterKeyMax | ParamType::MasterMidiChannel
        ) {
            self.note_names_changed();
        }
        if notify_host {
            self.mark_param_notification_pending(id);
            self.request_flush();
            self.mark_dirty();
        }
    }

    pub fn params_version(&self) -> u64 {
        self.params_version.load(Ordering::Acquire)
    }

    pub fn bump_params_version(&self) {
        self.params_version.fetch_add(1, Ordering::Release);
    }

    pub fn mark_kit_changed(&self) {
        self.kit_version.fetch_add(1, Ordering::AcqRel);
        self.note_names_changed();
        self.mark_dirty();
    }

    fn mark_param_notification_pending(&self, id: ParamId) {
        let idx = id.as_index();
        let word = idx / 32;
        let bit = 1_u32 << (idx % 32);
        if let Some(w) = self.pending_param_notifications.get(word) {
            w.fetch_or(bit, Ordering::AcqRel);
        }
    }

    pub fn mark_gesture_begin_pending(&self, id: ParamId) {
        let idx = id.as_index();
        let word = idx / 32;
        let bit = 1_u32 << (idx % 32);
        if let Some(w) = self.pending_gesture_begin.get(word) {
            w.fetch_or(bit, Ordering::AcqRel);
        }
        if let Some(w) = self.active_local_gestures.get(word) {
            w.fetch_or(bit, Ordering::AcqRel);
        }
        self.mark_dirty();
    }

    pub fn mark_gesture_end_pending(&self, id: ParamId) {
        let idx = id.as_index();
        let word = idx / 32;
        let bit = 1_u32 << (idx % 32);
        if let Some(w) = self.pending_gesture_end.get(word) {
            w.fetch_or(bit, Ordering::AcqRel);
        }
        if let Some(w) = self.active_local_gestures.get(word) {
            w.fetch_and(!bit, Ordering::AcqRel);
        }
        self.mark_dirty();
    }

    pub fn set_param_from_host(&self, id: ParamId, value: f64) {
        self.set_param_internal(id, value, false);
    }

    pub fn set_param_outbound_only(&self, id: ParamId, value: f64) {
        self.set_param_internal(id, value, true);
    }

    pub fn set_bool_param_outbound_only(&self, id: ParamId, value: bool) {
        self.set_param_internal(id, if value { 1.0 } else { 0.0 }, true);
    }

    pub fn is_gesture_active(&self, id: ParamId) -> bool {
        let idx = id.as_index();
        let word = idx / 32;
        let bit = 1_u32 << (idx % 32);
        self.active_local_gestures
            .get(word)
            .map(|w| (w.load(Ordering::Acquire) & bit) != 0)
            .unwrap_or(false)
    }

    pub fn set_gesture_active(&self, id: ParamId, active: bool) {
        let idx = id.as_index();
        let word = idx / 32;
        let bit = 1_u32 << (idx % 32);
        if let Some(w) = self.active_local_gestures.get(word) {
            if active {
                w.fetch_or(bit, Ordering::AcqRel);
            } else {
                w.fetch_and(!bit, Ordering::AcqRel);
            }
        }
    }

    pub fn take_pending_param_notifications(&self) -> Vec<u32> {
        self.pending_param_notifications
            .iter()
            .map(|w| w.swap(0, Ordering::AcqRel))
            .collect()
    }

    pub fn requeue_pending_param_notifications(&self, bits: &[u32]) {
        for (i, &b) in bits.iter().enumerate() {
            if b != 0
                && let Some(w) = self.pending_param_notifications.get(i)
            {
                w.fetch_or(b, Ordering::AcqRel);
            }
        }
    }

    pub fn take_pending_gesture_begin(&self) -> Vec<u32> {
        self.pending_gesture_begin
            .iter()
            .map(|w| w.swap(0, Ordering::AcqRel))
            .collect()
    }

    pub fn requeue_pending_gesture_begin(&self, bits: &[u32]) {
        for (i, &b) in bits.iter().enumerate() {
            if b != 0
                && let Some(w) = self.pending_gesture_begin.get(i)
            {
                w.fetch_or(b, Ordering::AcqRel);
            }
        }
    }

    pub fn take_pending_gesture_end(&self) -> Vec<u32> {
        self.pending_gesture_end
            .iter()
            .map(|w| w.swap(0, Ordering::AcqRel))
            .collect()
    }

    pub fn requeue_pending_gesture_end(&self, bits: &[u32]) {
        for (i, &b) in bits.iter().enumerate() {
            if b != 0
                && let Some(w) = self.pending_gesture_end.get(i)
            {
                w.fetch_or(b, Ordering::AcqRel);
            }
        }
    }

    pub fn set_output_peak_db(&self, peak_db: f32) {
        self.output_peak_db_l.store(peak_db, Ordering::Relaxed);
    }

    pub fn output_peak_db(&self) -> (f32, f32) {
        let peak = self.output_peak_db_l.load(Ordering::Relaxed);
        (peak, peak)
    }

    pub fn request_gui_closed(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(get_extension) = (*host).get_extension else {
                return;
            };
            let ext = get_extension(host, c"clap.gui".as_ptr());
            if ext.is_null() {
                return;
            }
            let gui = &*(ext as *const clap_host_gui);
            if let Some(closed) = gui.closed {
                closed(host, false);
            }
        }
    }

    fn request_flush(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(get_extension) = (*host).get_extension else {
                return;
            };
            let ext = get_extension(host, c"clap.params".as_ptr());
            if ext.is_null() {
                return;
            }
            let params = &*(ext as *const clap_host_params);
            if let Some(request_flush) = params.request_flush {
                request_flush(host);
            }
        }
    }

    fn mark_dirty(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(get_extension) = (*host).get_extension else {
                return;
            };
            let ext = get_extension(host, c"clap.state".as_ptr());
            if ext.is_null() {
                return;
            }
            let state = &*(ext as *const clap_host_state);
            if let Some(mark_dirty) = state.mark_dirty {
                mark_dirty(host);
            }
        }
    }

    fn note_names_changed(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(get_extension) = (*host).get_extension else {
                return;
            };
            let ext = get_extension(host, c"clap.note-name".as_ptr());
            if ext.is_null() {
                return;
            }
            let note_name = &*(ext as *const clap_host_note_name);
            if let Some(changed) = note_name.changed {
                changed(host);
            }
        }
    }
}

/// Peak-program meter logic: attack instantly to a new block peak, then decay
/// smoothly by `decay_db` so short transients remain visible in the GUI.
fn update_held_peak_db(prev_peak_db: f32, block_peak_db: f32, decay_db: f32) -> f32 {
    if block_peak_db >= prev_peak_db {
        block_peak_db
    } else {
        (prev_peak_db - decay_db).max(block_peak_db)
    }
}

fn apply_param_events_kick(
    shared: &SharedState,
    events: &InputEvents<'_>,
    changed: &mut [Option<(ParamId, f64)>; 32],
) -> bool {
    let mut overflow = false;
    let mut next_idx = 0;

    for index in 0..events.size() {
        let header = events.get(index);
        if header.space_id() != CLAP_CORE_EVENT_SPACE_ID {
            continue;
        }
        match header.r#type() {
            t if t == CLAP_EVENT_PARAM_GESTURE_BEGIN as u16 => {
                let gesture = unsafe {
                    &*((header.as_clap_event_header() as *const clap_event_header)
                        as *const clap_event_param_gesture)
                };
                if let Some(id) = ParamId::from_raw(gesture.param_id) {
                    shared.set_gesture_active(id, true);
                }
            }
            t if t == CLAP_EVENT_PARAM_GESTURE_END as u16 => {
                let gesture = unsafe {
                    &*((header.as_clap_event_header() as *const clap_event_header)
                        as *const clap_event_param_gesture)
                };
                if let Some(id) = ParamId::from_raw(gesture.param_id) {
                    shared.set_gesture_active(id, false);
                }
            }
            t if t == CLAP_EVENT_PARAM_VALUE as u16 => {
                if let Ok(param) = header.param_value() {
                    let raw: u32 = param.param_id().into();
                    if let Some(id) = ParamId::from_raw(raw) {
                        if shared.is_gesture_active(id) {
                            continue;
                        }
                        let incoming = sanitize_param_value(id, param.value());
                        shared.set_param_from_host(id, incoming);
                        if next_idx < changed.len() {
                            changed[next_idx] = Some((id, incoming));
                            next_idx += 1;
                        } else {
                            overflow = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    overflow
}

fn emit_pending_param_events_to_host(shared: &SharedState, out_events: &mut OutputEvents<'_>) {
    let pending_begin = shared.take_pending_gesture_begin();
    let pending_values = shared.take_pending_param_notifications();
    let pending_end = shared.take_pending_gesture_end();

    let mut failed_begin = vec![0u32; pending_begin.len()];
    let mut failed_values = vec![0u32; pending_values.len()];
    let mut failed_end = vec![0u32; pending_end.len()];

    for id in ParamId::all() {
        let idx = id.as_index();
        let word = idx / 32;
        let bit = 1_u32 << (idx % 32);

        if word < pending_begin.len() && pending_begin[word] & bit != 0 {
            let begin = ParamGesture::begin(ClapId::from(idx as u16));
            if out_events.try_push(begin).is_err() {
                failed_begin[word] |= bit;
            }
        }
        if word < pending_values.len() && pending_values[word] & bit != 0 {
            let event_builder = ParamValue::build()
                .param_id(ClapId::from(idx as u16))
                .value(shared.params.get(id));
            let event = event_builder.event();
            if out_events.try_push(event).is_err() {
                failed_values[word] |= bit;
            }
        }
        if word < pending_end.len() && pending_end[word] & bit != 0 {
            let end = ParamGesture::end(ClapId::from(idx as u16));
            if out_events.try_push(end).is_err() {
                failed_end[word] |= bit;
            }
        }
    }

    shared.requeue_pending_gesture_begin(&failed_begin);
    shared.requeue_pending_param_notifications(&failed_values);
    shared.requeue_pending_gesture_end(&failed_end);
}

#[derive(Debug, Copy, Clone)]
struct ParamGesture {
    inner: clap_event_param_gesture,
}

impl ParamGesture {
    fn begin(id: ClapId) -> Self {
        Self::new(id, CLAP_EVENT_PARAM_GESTURE_BEGIN as u16)
    }
    fn end(id: ClapId) -> Self {
        Self::new(id, CLAP_EVENT_PARAM_GESTURE_END as u16)
    }
    fn new(id: ClapId, event_type: u16) -> Self {
        use std::mem::size_of;
        Self {
            inner: clap_event_param_gesture {
                header: clap_event_header {
                    size: size_of::<clap_event_param_gesture>() as u32,
                    time: 0,
                    space_id: CLAP_CORE_EVENT_SPACE_ID,
                    r#type: event_type,
                    flags: 0,
                },
                param_id: id.into(),
            },
        }
    }
}

impl maolan_clap::events::Event for ParamGesture {
    fn header(&self) -> &maolan_clap::events::Header {
        unsafe { maolan_clap::events::Header::new_unchecked(&self.inner.header) }
    }
}

#[derive(Clone, Copy)]
struct OscParamSet {
    waveform: ParamType,
    freq: ParamType,
    amp: ParamType,
    phase: ParamType,
    fm_amount: ParamType,
    filter_type: ParamType,
    filter_cutoff: ParamType,
    filter_q: ParamType,
    distortion_type: ParamType,
    distortion_drive: ParamType,
}

#[derive(Clone, Copy)]
struct NoiseParamSet {
    noise_type: ParamType,
    amp: ParamType,
    density: ParamType,
    filter_type: ParamType,
    filter_cutoff: ParamType,
    filter_q: ParamType,
}

#[derive(Clone, Copy)]
struct LayerParamSet {
    enabled: ParamType,
    amp: ParamType,
    filter_type: ParamType,
    filter_cutoff: ParamType,
    filter_q: ParamType,
    distortion_type: ParamType,
    distortion_drive: ParamType,
    fm_routing1: ParamType,
    osc0: OscParamSet,
    osc1: OscParamSet,
    noise: NoiseParamSet,
}

fn layer_param_set(layer_idx: usize) -> LayerParamSet {
    match layer_idx {
        1 => LayerParamSet {
            enabled: ParamType::Layer1Enabled,
            amp: ParamType::Layer1Amp,
            filter_type: ParamType::Layer1FilterType,
            filter_cutoff: ParamType::Layer1FilterCutoff,
            filter_q: ParamType::Layer1FilterQ,
            distortion_type: ParamType::Layer1DistortionType,
            distortion_drive: ParamType::Layer1DistortionDrive,
            fm_routing1: ParamType::Layer1FmRouting1,
            osc0: OscParamSet {
                waveform: ParamType::Layer1Osc0Waveform,
                freq: ParamType::Layer1Osc0Freq,
                amp: ParamType::Layer1Osc0Amp,
                phase: ParamType::Layer1Osc0Phase,
                fm_amount: ParamType::Layer1Osc0FmAmount,
                filter_type: ParamType::Layer1Osc0FilterType,
                filter_cutoff: ParamType::Layer1Osc0FilterCutoff,
                filter_q: ParamType::Layer1Osc0FilterQ,
                distortion_type: ParamType::Layer1Osc0DistortionType,
                distortion_drive: ParamType::Layer1Osc0DistortionDrive,
            },
            osc1: OscParamSet {
                waveform: ParamType::Layer1Osc1Waveform,
                freq: ParamType::Layer1Osc1Freq,
                amp: ParamType::Layer1Osc1Amp,
                phase: ParamType::Layer1Osc1Phase,
                fm_amount: ParamType::Layer1Osc1FmAmount,
                filter_type: ParamType::Layer1Osc1FilterType,
                filter_cutoff: ParamType::Layer1Osc1FilterCutoff,
                filter_q: ParamType::Layer1Osc1FilterQ,
                distortion_type: ParamType::Layer1Osc1DistortionType,
                distortion_drive: ParamType::Layer1Osc1DistortionDrive,
            },
            noise: NoiseParamSet {
                noise_type: ParamType::Layer1NoiseType,
                amp: ParamType::Layer1NoiseAmp,
                density: ParamType::Layer1NoiseDensity,
                filter_type: ParamType::Layer1NoiseFilterType,
                filter_cutoff: ParamType::Layer1NoiseFilterCutoff,
                filter_q: ParamType::Layer1NoiseFilterQ,
            },
        },
        2 => LayerParamSet {
            enabled: ParamType::Layer2Enabled,
            amp: ParamType::Layer2Amp,
            filter_type: ParamType::Layer2FilterType,
            filter_cutoff: ParamType::Layer2FilterCutoff,
            filter_q: ParamType::Layer2FilterQ,
            distortion_type: ParamType::Layer2DistortionType,
            distortion_drive: ParamType::Layer2DistortionDrive,
            fm_routing1: ParamType::Layer2FmRouting1,
            osc0: OscParamSet {
                waveform: ParamType::Layer2Osc0Waveform,
                freq: ParamType::Layer2Osc0Freq,
                amp: ParamType::Layer2Osc0Amp,
                phase: ParamType::Layer2Osc0Phase,
                fm_amount: ParamType::Layer2Osc0FmAmount,
                filter_type: ParamType::Layer2Osc0FilterType,
                filter_cutoff: ParamType::Layer2Osc0FilterCutoff,
                filter_q: ParamType::Layer2Osc0FilterQ,
                distortion_type: ParamType::Layer2Osc0DistortionType,
                distortion_drive: ParamType::Layer2Osc0DistortionDrive,
            },
            osc1: OscParamSet {
                waveform: ParamType::Layer2Osc1Waveform,
                freq: ParamType::Layer2Osc1Freq,
                amp: ParamType::Layer2Osc1Amp,
                phase: ParamType::Layer2Osc1Phase,
                fm_amount: ParamType::Layer2Osc1FmAmount,
                filter_type: ParamType::Layer2Osc1FilterType,
                filter_cutoff: ParamType::Layer2Osc1FilterCutoff,
                filter_q: ParamType::Layer2Osc1FilterQ,
                distortion_type: ParamType::Layer2Osc1DistortionType,
                distortion_drive: ParamType::Layer2Osc1DistortionDrive,
            },
            noise: NoiseParamSet {
                noise_type: ParamType::Layer2NoiseType,
                amp: ParamType::Layer2NoiseAmp,
                density: ParamType::Layer2NoiseDensity,
                filter_type: ParamType::Layer2NoiseFilterType,
                filter_cutoff: ParamType::Layer2NoiseFilterCutoff,
                filter_q: ParamType::Layer2NoiseFilterQ,
            },
        },
        _ => LayerParamSet {
            enabled: ParamType::Layer0Enabled,
            amp: ParamType::Layer0Amp,
            filter_type: ParamType::Layer0FilterType,
            filter_cutoff: ParamType::Layer0FilterCutoff,
            filter_q: ParamType::Layer0FilterQ,
            distortion_type: ParamType::Layer0DistortionType,
            distortion_drive: ParamType::Layer0DistortionDrive,
            fm_routing1: ParamType::Layer0FmRouting1,
            osc0: OscParamSet {
                waveform: ParamType::Osc0Waveform,
                freq: ParamType::Osc0Freq,
                amp: ParamType::Osc0Amp,
                phase: ParamType::Osc0Phase,
                fm_amount: ParamType::Osc0FmAmount,
                filter_type: ParamType::Osc0FilterType,
                filter_cutoff: ParamType::Osc0FilterCutoff,
                filter_q: ParamType::Osc0FilterQ,
                distortion_type: ParamType::Osc0DistortionType,
                distortion_drive: ParamType::Osc0DistortionDrive,
            },
            osc1: OscParamSet {
                waveform: ParamType::Osc1Waveform,
                freq: ParamType::Osc1Freq,
                amp: ParamType::Osc1Amp,
                phase: ParamType::Osc1Phase,
                fm_amount: ParamType::Osc1FmAmount,
                filter_type: ParamType::Osc1FilterType,
                filter_cutoff: ParamType::Osc1FilterCutoff,
                filter_q: ParamType::Osc1FilterQ,
                distortion_type: ParamType::Osc1DistortionType,
                distortion_drive: ParamType::Osc1DistortionDrive,
            },
            noise: NoiseParamSet {
                noise_type: ParamType::NoiseType,
                amp: ParamType::NoiseAmp,
                density: ParamType::NoiseDensity,
                filter_type: ParamType::NoiseFilterType,
                filter_cutoff: ParamType::NoiseFilterCutoff,
                filter_q: ParamType::NoiseFilterQ,
            },
        },
    }
}

fn sync_params_from_kit_config(params: &ParamStore, config: &KitConfig) {
    params.set(
        ParamId::new(0, ParamType::HumanizerVelocity),
        config.humanizer_velocity as f64,
    );
    params.set(
        ParamId::new(0, ParamType::HumanizerTiming),
        config.humanizer_timing_ms as f64,
    );

    for (inst_idx, inst_cfg) in config.instruments.iter().enumerate().take(INSTRUMENT_COUNT) {
        let inst_id = |ty: ParamType| ParamId::new(inst_idx as u8, ty);
        let set = |ty: ParamType, value: f64| {
            params.set(inst_id(ty), sanitize_param_value(inst_id(ty), value));
        };
        let bool_value = |value: bool| f64::from(value);

        set(ParamType::MasterLength, inst_cfg.length_ms as f64);
        set(ParamType::MasterOutputGain, inst_cfg.output_gain_db as f64);
        set(
            ParamType::MasterNoteOffDecay,
            inst_cfg.note_off_decay_ms as f64,
        );
        set(
            ParamType::MasterNoteOffEnabled,
            bool_value(inst_cfg.note_off_enabled),
        );
        set(
            ParamType::MasterPitchToNote,
            bool_value(inst_cfg.pitch_to_note),
        );
        set(ParamType::MasterKeyMin, inst_cfg.key_min as f64);
        set(ParamType::MasterKeyMax, inst_cfg.key_max as f64);
        set(ParamType::MasterMidiChannel, inst_cfg.midi_channel as f64);
        set(ParamType::MasterMuted, bool_value(inst_cfg.muted));
        set(ParamType::MasterSoloed, bool_value(inst_cfg.soloed));
        set(
            ParamType::MasterFilterType,
            inst_cfg.master_filter_type as f64,
        );
        set(
            ParamType::MasterFilterCutoff,
            inst_cfg.master_filter_cutoff_hz as f64,
        );
        set(ParamType::MasterFilterQ, inst_cfg.master_filter_q as f64);
        set(
            ParamType::MasterDistortionType,
            inst_cfg.master_distortion_type as f64,
        );
        set(
            ParamType::MasterDistortionDrive,
            inst_cfg.master_distortion_drive as f64,
        );
        set(
            ParamType::MasterDistortionInputLimit,
            inst_cfg.master_distortion_input_limit as f64,
        );
        set(
            ParamType::MasterDistortionOutputLimit,
            inst_cfg.master_distortion_output_limit as f64,
        );
        set(
            ParamType::MasterLimiterThreshold,
            inst_cfg.master_limiter_threshold_db as f64,
        );
        set(
            ParamType::MasterLimiterRelease,
            inst_cfg.master_limiter_release_ms as f64,
        );

        for layer_idx in 0..LAYERS_PER_INSTRUMENT {
            let layer_cfg = inst_cfg.layers.get(layer_idx).cloned().unwrap_or_default();
            let layer_params = layer_param_set(layer_idx);
            set(layer_params.enabled, bool_value(layer_cfg.enabled));
            set(layer_params.amp, layer_cfg.amplitude as f64);
            set(layer_params.filter_type, layer_cfg.filter_type as f64);
            set(
                layer_params.filter_cutoff,
                layer_cfg.filter_cutoff_hz as f64,
            );
            set(layer_params.filter_q, layer_cfg.filter_q as f64);
            set(
                layer_params.distortion_type,
                layer_cfg.distortion_type as f64,
            );
            set(
                layer_params.distortion_drive,
                layer_cfg.distortion_drive as f64,
            );
            set(
                layer_params.fm_routing1,
                layer_cfg.fm_routing.get(1).copied().unwrap_or(0) as f64,
            );

            for (osc_idx, osc_params) in [layer_params.osc0, layer_params.osc1]
                .into_iter()
                .enumerate()
            {
                let osc_cfg = layer_cfg
                    .oscillators
                    .get(osc_idx)
                    .cloned()
                    .unwrap_or_default();
                set(osc_params.waveform, osc_cfg.waveform as f64);
                set(osc_params.freq, osc_cfg.base_freq_hz as f64);
                set(osc_params.amp, osc_cfg.amplitude as f64);
                set(
                    osc_params.phase,
                    (osc_cfg.initial_phase * 180.0 / PI) as f64,
                );
                set(osc_params.fm_amount, osc_cfg.fm_amount as f64);
                set(osc_params.filter_type, osc_cfg.filter_type as f64);
                set(osc_params.filter_cutoff, osc_cfg.filter_cutoff_hz as f64);
                set(osc_params.filter_q, osc_cfg.filter_q as f64);
                set(osc_params.distortion_type, osc_cfg.distortion_type as f64);
                set(osc_params.distortion_drive, osc_cfg.distortion_drive as f64);
            }

            let noise_cfg = layer_cfg.noise;
            set(layer_params.noise.noise_type, noise_cfg.noise_type as f64);
            set(layer_params.noise.amp, noise_cfg.amplitude as f64);
            set(layer_params.noise.density, noise_cfg.density as f64);
            set(layer_params.noise.filter_type, noise_cfg.filter_type as f64);
            set(
                layer_params.noise.filter_cutoff,
                noise_cfg.filter_cutoff_hz as f64,
            );
            set(layer_params.noise.filter_q, noise_cfg.filter_q as f64);
        }
    }
}

fn apply_params_to_synth(synth: &mut KickSynthesizer, params: &ParamStore) {
    synth.kit.humanizer_velocity = params.get(ParamId::new(0, ParamType::HumanizerVelocity)) as f32;
    synth.kit.humanizer_timing_ms = params.get(ParamId::new(0, ParamType::HumanizerTiming)) as f32;
    synth.kit.update_solo_state();

    for inst_idx in 0..synth.kit.instruments.len() {
        let inst_id = |ty: ParamType| ParamId::new(inst_idx as u8, ty);
        let inst = &mut synth.kit.instruments[inst_idx];

        inst.length_ms = params.get(inst_id(ParamType::MasterLength)) as f32;
        inst.output_gain_db = params.get(inst_id(ParamType::MasterOutputGain)) as f32;
        inst.note_off_decay_ms = params.get(inst_id(ParamType::MasterNoteOffDecay)) as f32;
        inst.note_off_enabled = params.get_bool(inst_id(ParamType::MasterNoteOffEnabled));
        inst.pitch_to_note = params.get_bool(inst_id(ParamType::MasterPitchToNote));
        inst.key_min = params.get(inst_id(ParamType::MasterKeyMin)) as u8;
        inst.key_max = params.get(inst_id(ParamType::MasterKeyMax)) as u8;
        inst.midi_channel = params.get(inst_id(ParamType::MasterMidiChannel)) as u8;
        inst.muted = params.get_bool(inst_id(ParamType::MasterMuted));
        inst.soloed = params.get_bool(inst_id(ParamType::MasterSoloed));
        inst.master_filter_type =
            kick_filter_type(params.get(inst_id(ParamType::MasterFilterType)) as u8);
        inst.master_filter_cutoff_hz = params.get(inst_id(ParamType::MasterFilterCutoff)) as f32;
        inst.master_filter_q = params.get(inst_id(ParamType::MasterFilterQ)) as f32;
        inst.master_distortion.ty =
            DistortionType::from_u8(params.get(inst_id(ParamType::MasterDistortionType)) as u8);
        inst.master_distortion.drive = params.get(inst_id(ParamType::MasterDistortionDrive)) as f32;
        inst.master_distortion.input_limit =
            params.get(inst_id(ParamType::MasterDistortionInputLimit)) as f32;
        inst.master_distortion.output_limit =
            params.get(inst_id(ParamType::MasterDistortionOutputLimit)) as f32;
        inst.master_distortion.volume_env = Envelope::flat(1.0);
        inst.master_limiter.threshold_db =
            params.get(inst_id(ParamType::MasterLimiterThreshold)) as f32;
        inst.master_limiter.release_ms =
            params.get(inst_id(ParamType::MasterLimiterRelease)) as f32;
        inst.global_amp_env = Envelope::flat(1.0);

        for layer_idx in 0..inst.layers.len() {
            let layer_params = layer_param_set(layer_idx);
            let layer = &mut inst.layers[layer_idx];
            layer.enabled = params.get_bool(inst_id(layer_params.enabled));
            layer.amplitude = params.get(inst_id(layer_params.amp)) as f32;
            layer.filter_type =
                kick_filter_type(params.get(inst_id(layer_params.filter_type)) as u8);
            layer.filter_cutoff_hz = params.get(inst_id(layer_params.filter_cutoff)) as f32;
            layer.filter_q = params.get(inst_id(layer_params.filter_q)) as f32;
            layer.distortion.ty =
                DistortionType::from_u8(params.get(inst_id(layer_params.distortion_type)) as u8);
            layer.distortion.drive = params.get(inst_id(layer_params.distortion_drive)) as f32;
            layer.distortion.volume_env = Envelope::flat(1.0);
            layer.fm_routing[0] = 0;
            layer.fm_routing[1] = u8::from(params.get(inst_id(layer_params.fm_routing1)) > 0.0);

            for (osc_idx, osc_params) in [layer_params.osc0, layer_params.osc1]
                .into_iter()
                .enumerate()
            {
                let osc = &mut layer.oscillators[osc_idx];
                oscillator::set_waveform(
                    osc,
                    Waveform::from_u8(params.get(inst_id(osc_params.waveform)) as u8),
                );
                osc.set_base_freq_hz(params.get(inst_id(osc_params.freq)) as f32);
                osc.set_amplitude(params.get(inst_id(osc_params.amp)) as f32);
                osc.set_initial_phase(phase_degrees_to_radians(
                    params.get(inst_id(osc_params.phase)) as f32,
                ));
                osc.set_fm_amount(params.get(inst_id(osc_params.fm_amount)) as f32);
                osc.set_filter_type(kick_filter_type(
                    params.get(inst_id(osc_params.filter_type)) as u8,
                ));
                osc.set_filter_cutoff_hz(params.get(inst_id(osc_params.filter_cutoff)) as f32);
                osc.set_filter_q(params.get(inst_id(osc_params.filter_q)) as f32);
                osc.set_distortion_type(DistortionType::from_u8(
                    params.get(inst_id(osc_params.distortion_type)) as u8,
                ));
                osc.set_distortion_drive(params.get(inst_id(osc_params.distortion_drive)) as f32);
                osc.set_filter_cutoff_env(None);
                osc.set_filter_q_env(None);
                osc.set_pitch_shift_env(None);
            }

            let noise_params = layer_params.noise;
            let noise = &mut layer.noise;
            noise.noise_type =
                NoiseType::from_u8(params.get(inst_id(noise_params.noise_type)) as u8);
            noise.amplitude = params.get(inst_id(noise_params.amp)) as f32;
            noise.density = params.get(inst_id(noise_params.density)) as f32;
            noise.filter_type =
                kick_filter_type(params.get(inst_id(noise_params.filter_type)) as u8);
            noise.filter_cutoff_hz = params.get(inst_id(noise_params.filter_cutoff)) as f32;
            noise.filter_q = params.get(inst_id(noise_params.filter_q)) as f32;
            noise.amp_env = Envelope::flat(1.0);
            noise.density_env = Envelope::flat(1.0);
        }
    }
}
fn apply_osc_param(osc: &mut Oscillator, ty: ParamType, value: f64) {
    use ParamType::*;
    match ty {
        Osc0Waveform | Osc1Waveform => {
            oscillator::set_waveform(osc, Waveform::from_u8(value as u8));
        }
        Osc0Freq | Osc1Freq => {
            osc.set_base_freq_hz_preserving_freq_env(value as f32);
        }
        Osc0Amp | Osc1Amp => {
            osc.set_amplitude(value as f32);
        }
        Osc0Phase | Osc1Phase => {
            osc.set_initial_phase(phase_degrees_to_radians(value as f32));
        }
        Osc0FmAmount | Osc1FmAmount => {
            osc.set_fm_amount(value as f32);
        }
        Osc0FilterType | Osc1FilterType => {
            osc.set_filter_type(kick_filter_type(value as u8));
        }
        Osc0FilterCutoff | Osc1FilterCutoff => {
            osc.set_filter_cutoff_hz(value as f32);
        }
        Osc0FilterQ | Osc1FilterQ => {
            osc.set_filter_q(value as f32);
        }
        Osc0DistortionType | Osc1DistortionType => {
            osc.set_distortion_type(DistortionType::from_u8(value as u8));
        }
        Osc0DistortionDrive | Osc1DistortionDrive => {
            osc.set_distortion_drive(value as f32);
        }
        _ => {}
    }
}

#[derive(Default)]
#[allow(dead_code)]
struct DirtyFlags {
    kit: bool,
    master: bool,
    layer0: bool,
    layer12: bool,
    osc0: bool,
    osc1: bool,
    osc2: bool,
    noise: bool,
}

#[allow(dead_code)]
fn apply_param_id(
    synth: &mut KickSynthesizer,
    _params: &ParamStore,
    id: ParamId,
    value: f64,
    dirty: &mut DirtyFlags,
) -> bool {
    let inst_idx = id.instrument() as usize;
    if inst_idx >= synth.kit.instruments.len() {
        return false;
    }

    match id.param_type() {
        ParamType::HumanizerVelocity => {
            synth.kit.humanizer_velocity = value as f32;
            dirty.kit = true;
        }
        ParamType::HumanizerTiming => {
            synth.kit.humanizer_timing_ms = value as f32;
            dirty.kit = true;
        }
        ParamType::ActiveInstrument => {
            // GUI-only state; nothing to update in the DSP.
        }

        // Master
        ParamType::MasterLength => {
            synth.kit.instruments[inst_idx].length_ms = value as f32;
            dirty.master = true;
        }
        ParamType::MasterOutputGain => {
            synth.kit.instruments[inst_idx].output_gain_db = value as f32;
            dirty.master = true;
        }
        ParamType::MasterNoteOffDecay => {
            synth.kit.instruments[inst_idx].note_off_decay_ms = value as f32;
            dirty.master = true;
        }
        ParamType::MasterNoteOffEnabled => {
            synth.kit.instruments[inst_idx].note_off_enabled = value != 0.0;
            dirty.master = true;
        }
        ParamType::MasterPitchToNote => {
            synth.kit.instruments[inst_idx].pitch_to_note = value != 0.0;
            dirty.master = true;
        }
        ParamType::MasterKeyMin => {
            synth.kit.instruments[inst_idx].key_min = value as u8;
            dirty.master = true;
        }
        ParamType::MasterKeyMax => {
            synth.kit.instruments[inst_idx].key_max = value as u8;
            dirty.master = true;
        }
        ParamType::MasterMidiChannel => {
            synth.kit.instruments[inst_idx].midi_channel = value as u8;
            dirty.master = true;
        }
        ParamType::MasterMuted => {
            synth.kit.instruments[inst_idx].muted = value != 0.0;
            dirty.master = true;
        }
        ParamType::MasterSoloed => {
            synth.kit.instruments[inst_idx].soloed = value != 0.0;
            synth.kit.update_solo_state();
            dirty.master = true;
        }
        ParamType::MasterFilterType => {
            synth.kit.instruments[inst_idx].master_filter_type = kick_filter_type(value as u8);
            dirty.master = true;
        }
        ParamType::MasterFilterCutoff => {
            synth.kit.instruments[inst_idx].master_filter_cutoff_hz = value as f32;
            dirty.master = true;
        }
        ParamType::MasterFilterQ => {
            synth.kit.instruments[inst_idx].master_filter_q = value as f32;
            dirty.master = true;
        }
        ParamType::MasterDistortionType => {
            synth.kit.instruments[inst_idx].master_distortion.ty =
                DistortionType::from_u8(value as u8);
            dirty.master = true;
        }
        ParamType::MasterDistortionDrive => {
            synth.kit.instruments[inst_idx].master_distortion.drive = value as f32;
            dirty.master = true;
        }
        ParamType::MasterDistortionInputLimit => {
            synth.kit.instruments[inst_idx]
                .master_distortion
                .input_limit = value as f32;
            dirty.master = true;
        }
        ParamType::MasterDistortionOutputLimit => {
            synth.kit.instruments[inst_idx]
                .master_distortion
                .output_limit = value as f32;
            dirty.master = true;
        }
        ParamType::MasterLimiterThreshold => {
            synth.kit.instruments[inst_idx].master_limiter.threshold_db = value as f32;
            dirty.master = true;
        }
        ParamType::MasterLimiterRelease => {
            synth.kit.instruments[inst_idx].master_limiter.release_ms = value as f32;
            dirty.master = true;
        }

        // Layer 0
        ParamType::Layer0Enabled => {
            synth.kit.instruments[inst_idx].layers[0].enabled = value != 0.0;
            dirty.layer0 = true;
        }
        ParamType::Layer0Amp => {
            synth.kit.instruments[inst_idx].layers[0].amplitude = value as f32;
            dirty.layer0 = true;
        }
        ParamType::Layer0FilterType => {
            synth.kit.instruments[inst_idx].layers[0].filter_type = kick_filter_type(value as u8);
            dirty.layer0 = true;
        }
        ParamType::Layer0FilterCutoff => {
            synth.kit.instruments[inst_idx].layers[0].filter_cutoff_hz = value as f32;
            dirty.layer0 = true;
        }
        ParamType::Layer0FilterQ => {
            synth.kit.instruments[inst_idx].layers[0].filter_q = value as f32;
            dirty.layer0 = true;
        }
        ParamType::Layer0DistortionType => {
            synth.kit.instruments[inst_idx].layers[0].distortion.ty =
                DistortionType::from_u8(value as u8);
            dirty.layer0 = true;
        }
        ParamType::Layer0DistortionDrive => {
            synth.kit.instruments[inst_idx].layers[0].distortion.drive = value as f32;
            dirty.layer0 = true;
        }
        ParamType::Layer0FmRouting1 => {
            synth.kit.instruments[inst_idx].layers[0].fm_routing[0] = 0;
            synth.kit.instruments[inst_idx].layers[0].fm_routing[1] = u8::from(value > 0.0);
            dirty.layer0 = true;
        }

        // Layer 1/2
        ParamType::Layer1Enabled => {
            synth.kit.instruments[inst_idx].layers[1].enabled = value != 0.0;
            dirty.layer12 = true;
        }
        ParamType::Layer1Amp => {
            synth.kit.instruments[inst_idx].layers[1].amplitude = value as f32;
            dirty.layer12 = true;
        }
        ParamType::Layer2Enabled => {
            synth.kit.instruments[inst_idx].layers[2].enabled = value != 0.0;
            dirty.layer12 = true;
        }
        ParamType::Layer2Amp => {
            synth.kit.instruments[inst_idx].layers[2].amplitude = value as f32;
            dirty.layer12 = true;
        }

        // Oscillator 0
        ParamType::Osc0Waveform
        | ParamType::Osc0Freq
        | ParamType::Osc0Amp
        | ParamType::Osc0Phase
        | ParamType::Osc0FmAmount
        | ParamType::Osc0FilterType
        | ParamType::Osc0FilterCutoff
        | ParamType::Osc0FilterQ
        | ParamType::Osc0DistortionType
        | ParamType::Osc0DistortionDrive => {
            apply_osc_param(
                &mut synth.kit.instruments[inst_idx].layers[0].oscillators[0],
                id.param_type(),
                value,
            );
            dirty.osc0 = true;
        }

        // Oscillator 1
        ParamType::Osc1Waveform
        | ParamType::Osc1Freq
        | ParamType::Osc1Amp
        | ParamType::Osc1Phase
        | ParamType::Osc1FmAmount
        | ParamType::Osc1FilterType
        | ParamType::Osc1FilterCutoff
        | ParamType::Osc1FilterQ
        | ParamType::Osc1DistortionType
        | ParamType::Osc1DistortionDrive => {
            apply_osc_param(
                &mut synth.kit.instruments[inst_idx].layers[0].oscillators[1],
                id.param_type(),
                value,
            );
            dirty.osc1 = true;
        }

        // Noise
        ParamType::NoiseType => {
            synth.kit.instruments[inst_idx].layers[0].noise.noise_type =
                NoiseType::from_u8(value as u8);
            dirty.noise = true;
        }
        ParamType::NoiseAmp => {
            synth.kit.instruments[inst_idx].layers[0].noise.amplitude = value as f32;
            dirty.noise = true;
        }
        ParamType::NoiseDensity => {
            synth.kit.instruments[inst_idx].layers[0].noise.density = value as f32;
            dirty.noise = true;
        }
        ParamType::NoiseFilterType => {
            synth.kit.instruments[inst_idx].layers[0].noise.filter_type =
                kick_filter_type(value as u8);
            dirty.noise = true;
        }
        ParamType::NoiseFilterCutoff => {
            synth.kit.instruments[inst_idx].layers[0]
                .noise
                .filter_cutoff_hz = value as f32;
            dirty.noise = true;
        }
        ParamType::NoiseFilterQ => {
            synth.kit.instruments[inst_idx].layers[0].noise.filter_q = value as f32;
            dirty.noise = true;
        }
        _ => return false,
    }

    true
}

struct AudioProcessor {
    synth: KickSynthesizer,
    temp_buf: Vec<f32>,
    master_temp: Vec<f32>,
    last_kit_version: u64,
    last_params_version: u64,
    bus_data: Option<bus::PluginSharedData>,
    fft_scratch: Vec<f32>,
    fft_mag: Vec<f32>,
    fft_analyzer: fft::SpectrumAnalyzer,
}

fn trigger_matching_instruments(synth: &mut KickSynthesizer, channel: u8, key: u8, velocity: f32) {
    if velocity <= 0.0 {
        release_matching_instruments(synth, channel, key);
        return;
    }

    for inst_idx in 0..synth.kit.instruments.len() {
        let matches = synth.kit.instruments[inst_idx].matches_midi(channel, key);
        if matches {
            synth.trigger(inst_idx, key, velocity);
        }
    }
}

fn release_matching_instruments(synth: &mut KickSynthesizer, channel: u8, key: u8) {
    for inst_idx in 0..synth.kit.instruments.len() {
        let matches = synth.kit.instruments[inst_idx].matches_midi(channel, key);
        if matches {
            synth.release(inst_idx);
        }
    }
}

fn handle_midi_note_message(synth: &mut KickSynthesizer, data: [u8; 3]) {
    let status = data[0] & 0xF0;
    let channel = data[0] & 0x0F;
    let key = data[1];
    let velocity = data[2];

    match status {
        0x90 => trigger_matching_instruments(synth, channel, key, velocity as f32 / 127.0),
        0x80 => release_matching_instruments(synth, channel, key),
        _ => {}
    }
}

impl AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32, bus_data: Option<bus::PluginSharedData>) -> Self {
        let frames = max_frames as usize;
        Self {
            synth: KickSynthesizer::new(sample_rate as f32),
            temp_buf: vec![0.0; frames],
            master_temp: vec![0.0; frames],
            last_kit_version: u64::MAX,
            last_params_version: 0,
            bus_data,
            fft_scratch: vec![0.0; frames],
            fft_mag: vec![0.0; 1024],
            fft_analyzer: fft::SpectrumAnalyzer::new(frames),
        }
    }

    fn reset(&mut self) {
        self.synth = KickSynthesizer::new(self.synth.sample_rate);
        self.last_kit_version = u64::MAX;
        self.last_params_version = 0;
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        let frames = process.frames_count() as usize;
        if self.temp_buf.len() < frames {
            self.temp_buf.resize(frames, 0.0);
            self.master_temp.resize(frames, 0.0);
        }

        let kit_ver = shared.kit_version.load(Ordering::Acquire);
        if kit_ver != self.last_kit_version {
            let kit = shared.kit.lock();
            self.synth.kit = kit.clone();
            self.last_kit_version = kit_ver;
            self.last_params_version = 0;
        }

        let mut changed_params: [Option<(ParamId, f64)>; 32] = [None; 32];
        let overflow = apply_param_events_kick(shared, &process.in_events(), &mut changed_params);
        {
            let mut out_events = process.out_events();
            emit_pending_param_events_to_host(shared, &mut out_events);
        }

        let params_version = shared.params_version();
        if params_version != self.last_params_version {
            let any_changed = changed_params.iter().any(|x| x.is_some());
            let mut use_incremental = self.last_params_version != 0 && !overflow && any_changed;
            let mut dirty = DirtyFlags::default();

            if use_incremental {
                for item in changed_params.iter().flatten() {
                    let (id, value) = *item;
                    if !apply_param_id(&mut self.synth, &shared.params, id, value, &mut dirty) {
                        use_incremental = false;
                        break;
                    }
                }
            }

            if !use_incremental {
                apply_params_to_synth(&mut self.synth, &shared.params);
            }
            self.last_params_version = params_version;
        }

        let events = process.in_events();
        for i in 0..events.size() {
            let header = unsafe { events.get_unchecked(i) };
            if header.space_id() != CLAP_CORE_EVENT_SPACE_ID {
                continue;
            }
            let evt_type = header.r#type() as u32;
            match evt_type {
                CLAP_EVENT_NOTE_ON => {
                    if let Ok(note) = header.note() {
                        let velocity = note.velocity() as f32;
                        let key = note.key() as u8;
                        let channel = note.channel() as u8;
                        trigger_matching_instruments(&mut self.synth, channel, key, velocity);
                    }
                }
                CLAP_EVENT_NOTE_OFF => {
                    if let Ok(note) = header.note() {
                        let key = note.key() as u8;
                        let channel = note.channel() as u8;
                        release_matching_instruments(&mut self.synth, channel, key);
                    }
                }
                CLAP_EVENT_MIDI => {
                    let midi = unsafe {
                        &*((header.as_clap_event_header() as *const clap_event_header)
                            as *const clap_event_midi)
                    };
                    handle_midi_note_message(&mut self.synth, midi.data);
                }
                _ => {}
            }
        }

        let outputs_count = process.audio_outputs_count() as usize;
        self.master_temp[..frames].fill(0.0);

        for port_idx in 0..outputs_count {
            let mut out_port = process.audio_outputs(port_idx as u32);
            for channel_idx in 0..out_port.channel_count() {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(
                        out_port.data32(channel_idx).as_mut_ptr(),
                        frames,
                    )
                };
                out.fill(0.0);
            }
        }

        for inst_idx in 0..self.synth.kit.instruments.len() {
            self.temp_buf[..frames].fill(0.0);
            let playing = self
                .synth
                .read_instrument(inst_idx, &mut self.temp_buf[..frames]);
            if playing {
                crate::simd::add_inplace(&mut self.master_temp[..frames], &self.temp_buf[..frames]);
            }
        }

        if outputs_count > 0 {
            let mut out_port = process.audio_outputs(0);
            let ch_count = out_port.channel_count() as usize;
            if ch_count >= 1 {
                let out = unsafe {
                    std::slice::from_raw_parts_mut(out_port.data32(0).as_mut_ptr(), frames)
                };
                out.copy_from_slice(&self.master_temp[..frames]);
            }
        }

        let peak = crate::simd::peak_abs(&self.master_temp[..frames]);
        let block_peak_db = if peak > 1.0e-12 {
            20.0 * peak.log10()
        } else {
            FADER_MIN_DB
        };

        // Peak-program meter: attack instantly, decay smoothly so short kicks
        // remain visible instead of flickering once per audio block.
        const METER_DECAY_DB_PER_SEC: f32 = 60.0;
        let block_duration_sec = frames as f32 / self.synth.sample_rate;
        let decay_db = METER_DECAY_DB_PER_SEC * block_duration_sec;
        let prev_peak_db = shared.output_peak_db_l.load(Ordering::Relaxed);
        let held_peak_db = update_held_peak_db(prev_peak_db, block_peak_db, decay_db);
        shared.set_output_peak_db(held_peak_db);

        let mut display = shared.waveform_display.lock();
        let num = self.synth.num_samples(0);
        if num > 0 {
            display.0.resize(num, 0.0);
            display.1.resize(num, 0.0);
            self.synth.copy_active_buffer(&mut display.0);
            self.synth.copy_active_buffer(&mut display.1);
        }

        if let Some(ref bus) = self.bus_data
            && bus::needs(bus::NEED_FFT)
        {
            self.fft_scratch[..frames].fill(0.0);
            self.fft_scratch[..frames].copy_from_slice(&self.master_temp[..frames]);
            if let Some(slot) = bus.fft_slot() {
                let n = frames.min(1024);
                self.fft_analyzer
                    .process(&self.fft_scratch[..frames], &mut self.fft_mag[..n]);
                slot.write(|fft| {
                    fft::magnitude_to_db(&self.fft_mag[..n], &mut fft.bins[..n], -90.0);
                    fft.valid_bins = n;
                });
            }
        }

        CLAP_PROCESS_CONTINUE
    }
}

type Instance = crate::common::clap_harness::PluginInstance<SharedState, AudioProcessor, GuiBridge>;

#[inline]
unsafe fn instance(plugin: *const clap_plugin) -> &'static Instance {
    unsafe {
        crate::common::clap_harness::instance::<SharedState, AudioProcessor, GuiBridge, ()>(plugin)
    }
}

impl crate::common::clap_harness::SharedBase for SharedState {
    fn set_host(&self, host: *const clap_host) {
        self.host.store(host.cast_mut(), Ordering::Release);
    }

    fn clear_host(&self) {
        self.host.store(std::ptr::null_mut(), Ordering::Release);
    }

    fn set_sample_rate(&self, sample_rate: f64) {
        self.sample_rate.store(sample_rate, Ordering::Release);
    }
}

impl crate::common::clap_harness::Processor<SharedState> for AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32, bus_data: Option<bus::PluginSharedData>) -> Self {
        AudioProcessor::new(sample_rate, max_frames, bus_data)
    }

    fn reset(&mut self) {
        AudioProcessor::reset(self)
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        AudioProcessor::process(self, shared, process)
    }
}

unsafe extern "C-unwind" fn ext_audio_ports_count(
    plugin: *const clap_plugin,
    is_input: bool,
) -> u32 {
    if is_input {
        return 0;
    }
    let instance = unsafe { instance(plugin) };
    instance.shared.output_port_count.load(Ordering::Acquire)
}

unsafe extern "C-unwind" fn ext_audio_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if is_input || info.is_null() {
        return false;
    }
    let instance = unsafe { instance(plugin) };
    if index != 0 || index >= instance.shared.output_port_count.load(Ordering::Acquire) {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = index;
    info.channel_count = 1;
    info.port_type = CLAP_PORT_MONO.as_ptr();
    info.flags = CLAP_AUDIO_PORT_IS_MAIN;
    copy_str_to_array("Main", &mut info.name);
    info.in_place_pair = CLAP_INVALID_ID;
    true
}

static AUDIO_PORTS_EXT: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(ext_audio_ports_count),
    get: Some(ext_audio_ports_get),
};

unsafe extern "C-unwind" fn ext_note_ports_count(
    _plugin: *const clap_plugin,
    is_input: bool,
) -> u32 {
    if is_input { 1 } else { 0 }
}

unsafe extern "C-unwind" fn ext_note_ports_get(
    _plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_note_port_info,
) -> bool {
    if !is_input || index != 0 || info.is_null() {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = 0;
    info.supported_dialects = CLAP_NOTE_DIALECT_MIDI;
    info.preferred_dialect = CLAP_NOTE_DIALECT_MIDI;
    copy_str_to_array("MIDI In", &mut info.name);
    true
}

static NOTE_PORTS_EXT: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(ext_note_ports_count),
    get: Some(ext_note_ports_get),
};

fn build_note_names(shared: &SharedState) -> Vec<(u8, String)> {
    let kit = shared.kit.lock();
    let mut names_by_note: Vec<Vec<String>> = vec![Vec::new(); 128];
    for (idx, inst) in kit.instruments.iter().enumerate() {
        let name = inst.name.trim();
        if name.is_empty() {
            continue;
        }
        let key_min = shared
            .params
            .get(ParamId::new(idx as u8, ParamType::MasterKeyMin))
            .round()
            .clamp(0.0, 127.0) as u8;
        let key_max = shared
            .params
            .get(ParamId::new(idx as u8, ParamType::MasterKeyMax))
            .round()
            .clamp(0.0, 127.0) as u8;
        for note in key_min.min(key_max)..=key_min.max(key_max) {
            names_by_note[note as usize].push(name.to_string());
        }
    }

    names_by_note
        .into_iter()
        .enumerate()
        .filter_map(|(note, names)| {
            if names.is_empty() {
                None
            } else {
                Some((note as u8, names.join(" / ")))
            }
        })
        .collect()
}

unsafe extern "C-unwind" fn ext_note_name_count(plugin: *const clap_plugin) -> u32 {
    if plugin.is_null() {
        return 0;
    }
    let inst = unsafe { instance(plugin) };
    build_note_names(&inst.shared).len() as u32
}

unsafe extern "C-unwind" fn ext_note_name_get(
    plugin: *const clap_plugin,
    index: u32,
    note_name: *mut clap_note_name,
) -> bool {
    if plugin.is_null() || note_name.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let names = build_note_names(&inst.shared);
    let Some((note, name)) = names.get(index as usize) else {
        return false;
    };

    let out = unsafe { &mut *note_name };
    out.name.fill(0);
    let bytes = name.as_bytes();
    let len = bytes.len().min(out.name.len() - 1);
    for (i, &b) in bytes.iter().enumerate().take(len) {
        out.name[i] = b as c_char;
    }
    out.port = -1;
    out.key = *note as i16;
    out.channel = -1;
    true
}

static NOTE_NAME_EXT: clap_plugin_note_name = clap_plugin_note_name {
    count: Some(ext_note_name_count),
    get: Some(ext_note_name_get),
};

unsafe extern "C-unwind" fn ext_params_count(_plugin: *const clap_plugin) -> u32 {
    ParamId::COUNT as u32
}

unsafe extern "C-unwind" fn ext_params_get_info(
    _plugin: *const clap_plugin,
    param_index: u32,
    param_info: *mut clap_param_info,
) -> bool {
    if param_info.is_null() {
        return false;
    }
    let id = match ParamId::from_index(param_index as usize) {
        Some(id) => id,
        None => return false,
    };
    let def = param_type_def(id.param_type());
    let info = unsafe { &mut *param_info };
    info.id = id.0 as clap_id;
    info.flags = def.flags;
    let name = param_name(id);
    copy_str_to_array(&name, &mut info.name);
    copy_str_to_array(def.base_module, &mut info.module);
    info.min_value = def.min;
    info.max_value = def.max;
    info.default_value = def.default;
    true
}

unsafe extern "C-unwind" fn ext_params_get_value(
    plugin: *const clap_plugin,
    param_id: clap_id,
    out_value: *mut f64,
) -> bool {
    if plugin.is_null() || out_value.is_null() {
        return false;
    }
    let raw: u32 = param_id;
    let id = match ParamId::from_raw(raw) {
        Some(id) => id,
        None => return false,
    };
    let inst = unsafe { instance(plugin) };
    unsafe { *out_value = inst.shared.params.get(id) };
    true
}

unsafe extern "C-unwind" fn ext_params_value_to_text(
    _plugin: *const clap_plugin,
    _param_id: clap_id,
    _value: f64,
    _out_buffer: *mut c_char,
    _out_capacity: u32,
) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_params_text_to_value(
    _plugin: *const clap_plugin,
    _param_id: clap_id,
    _param_value_text: *const c_char,
    _out_value: *mut f64,
) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_params_flush(
    plugin: *const clap_plugin,
    in_events: *const maolan_clap::ffi::clap_input_events,
    out_events: *const maolan_clap::ffi::clap_output_events,
) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    if !in_events.is_null() {
        let input = unsafe { InputEvents::new_unchecked(&*in_events) };
        let mut _changed = [None; 32];
        let _ = apply_param_events_kick(&inst.shared, &input, &mut _changed);
    }
    if !out_events.is_null() {
        let mut output = unsafe { OutputEvents::new_unchecked(&*out_events) };
        emit_pending_param_events_to_host(&inst.shared, &mut output);
    }
}

static PARAMS_EXT: clap_plugin_params = clap_plugin_params {
    count: Some(ext_params_count),
    get_info: Some(ext_params_get_info),
    get_value: Some(ext_params_get_value),
    value_to_text: Some(ext_params_value_to_text),
    text_to_value: Some(ext_params_text_to_value),
    flush: Some(ext_params_flush),
};

unsafe extern "C-unwind" fn ext_state_save(
    plugin: *const clap_plugin,
    stream: *const clap_ostream,
) -> bool {
    if plugin.is_null() || stream.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let kit = inst.shared.kit.lock();
    let state = KitState::from_runtime(&inst.shared.params, &kit_to_config(&kit));
    drop(kit);
    let bytes = match state.to_bytes() {
        Ok(b) => b,
        Err(_) => return false,
    };
    let mut stream = unsafe { OStream::new_unchecked(stream) };
    stream.write_all(&bytes).is_ok()
}

unsafe extern "C-unwind" fn ext_state_load(
    plugin: *const clap_plugin,
    stream: *const clap_istream,
) -> bool {
    if plugin.is_null() || stream.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let mut stream = unsafe { IStream::new_unchecked(stream) };
    let mut bytes = Vec::new();
    if stream.read_to_end(&mut bytes).is_err() {
        return false;
    }
    match KitState::from_bytes(&bytes) {
        Ok(state) => {
            apply_kit_state(&inst.shared, &state);
            true
        }
        Err(_) => false,
    }
}

/// Applies a saved [`KitState`] to a running instance exactly like CLAP
/// session restore: sync the params from the kit config, re-apply param
/// overrides, then rebuild the kit (reloading any referenced samples) and
/// republish it to the audio thread.
fn apply_kit_state(shared: &SharedState, state: &KitState) {
    let kit_cfg = state.kit.clone();
    sync_params_from_kit_config(&shared.params, &kit_cfg);
    state.apply_param_overrides(&shared.params);
    shared.bump_params_version();
    let sample_rate = shared.sample_rate();
    let mut kit = shared.kit.lock();
    let mut synth = KickSynthesizer::new(sample_rate);
    synth.kit = config_to_kit(&kit_cfg, sample_rate);
    apply_params_to_synth(&mut synth, &shared.params);
    *kit = synth.kit;
    shared.kit_version.fetch_add(1, Ordering::AcqRel);
    drop(kit);
    shared.sync_output_port_count();
    shared.request_audio_ports_rescan();
    shared.note_names_changed();
}

impl crate::common::preset::PresetProvider for SharedState {
    const DIR_NAME: &'static str = "kick";
    const FORMAT: &'static str = "maolan-kick-preset";

    fn save_preset(&self, path: &std::path::Path) -> Result<(), std::string::String> {
        let kit = self.kit.lock();
        let state = KitState::from_runtime(&self.params, &kit_to_config(&kit));
        drop(kit);
        crate::common::preset::write_envelope(path, Self::FORMAT, None, &state)
    }

    fn load_preset(&self, path: &std::path::Path) -> Result<(), std::string::String> {
        let envelope = crate::common::preset::read_envelope::<KitState>(path, Self::FORMAT)?;
        apply_kit_state(self, &envelope.state);
        self.mark_dirty();
        Ok(())
    }
}

static STATE_EXT: clap_plugin_state = clap_plugin_state {
    save: Some(ext_state_save),
    load: Some(ext_state_load),
};

unsafe extern "C-unwind" fn ext_tail_get(_plugin: *const clap_plugin) -> u32 {
    0
}

static TAIL_EXT: clap_plugin_tail = clap_plugin_tail {
    get: Some(ext_tail_get),
};

pub fn kit_to_config(kit: &crate::kick::dsp::Kit) -> KitConfig {
    use crate::kick::state::*;
    KitConfig {
        humanizer_velocity: kit.humanizer_velocity,
        humanizer_timing_ms: kit.humanizer_timing_ms,
        instruments: kit
            .instruments
            .iter()
            .map(|inst| InstrumentConfig {
                name: inst.name.clone(),
                layers: inst
                    .layers
                    .iter()
                    .map(|layer| LayerConfig {
                        oscillators: layer
                            .oscillators
                            .iter()
                            .map(|osc| OscillatorConfig {
                                waveform: oscillator::waveform(osc) as u8,
                                base_freq_hz: osc.base_freq_hz(),
                                amplitude: osc.amplitude(),
                                initial_phase: osc.initial_phase(),
                                fm_amount: osc.fm_amount(),
                                pitch_to_note: osc.pitch_to_note(),
                                filter_type: osc.filter_type() as u8,
                                filter_cutoff_hz: osc.filter_cutoff_hz(),
                                filter_q: osc.filter_q(),
                                distortion_type: osc.distortion().map(|d| d.ty as u8).unwrap_or(1),
                                distortion_drive: osc.distortion().map(|d| d.drive).unwrap_or(0.0),
                                sample_data: osc.sample_buffer().map(|(buffer, _sr)| {
                                    use base64::{Engine as _, engine::general_purpose};
                                    let bytes: Vec<u8> =
                                        buffer.iter().flat_map(|&f| f.to_le_bytes()).collect();
                                    general_purpose::STANDARD.encode(&bytes)
                                }),
                                sample_rate: osc
                                    .sample_buffer()
                                    .map(|(_buffer, sr)| sr)
                                    .unwrap_or(48000.0),
                                pitch_env: osc
                                    .pitch_env()
                                    .map_or_else(default_flat_env, |e| e.into()),
                                amp_env: osc.amp_env().map_or_else(default_amp_env, |e| e.into()),
                                filter_cutoff_env: osc
                                    .filter_cutoff_env()
                                    .map_or_else(default_flat_env, |e| e.into()),
                                filter_q_env: osc
                                    .filter_q_env()
                                    .map_or_else(default_flat_env, |e| e.into()),
                                pitch_shift_env: osc
                                    .pitch_shift_env()
                                    .map_or_else(default_flat_env, |e| e.into()),
                                freq_env: osc
                                    .freq_env()
                                    .map_or_else(default_flat_env, |e| e.into()),
                                freq_env_mode: osc.freq_env_mode() as u8,
                            })
                            .collect(),
                        noise: NoiseConfig {
                            noise_type: layer.noise.noise_type as u8,
                            amplitude: layer.noise.amplitude,
                            density: layer.noise.density,
                            filter_type: layer.noise.filter_type as u8,
                            filter_cutoff_hz: layer.noise.filter_cutoff_hz,
                            filter_q: layer.noise.filter_q,
                            amp_env: (&layer.noise.amp_env).into(),
                            density_env: (&layer.noise.density_env).into(),
                        },
                        enabled: layer.enabled,
                        amplitude: layer.amplitude,
                        filter_type: layer.filter_type as u8,
                        filter_cutoff_hz: layer.filter_cutoff_hz,
                        filter_q: layer.filter_q,
                        distortion_type: layer.distortion.ty as u8,
                        distortion_drive: layer.distortion.drive,
                        fm_routing: layer.fm_routing.to_vec(),
                    })
                    .collect(),
                master_filter_type: inst.master_filter_type as u8,
                master_filter_cutoff_hz: inst.master_filter_cutoff_hz,
                master_filter_q: inst.master_filter_q,
                master_distortion_type: inst.master_distortion.ty as u8,
                master_distortion_drive: inst.master_distortion.drive,
                master_distortion_input_limit: inst.master_distortion.input_limit,
                master_distortion_output_limit: inst.master_distortion.output_limit,
                master_limiter_threshold_db: inst.master_limiter.threshold_db,
                master_limiter_release_ms: inst.master_limiter.release_ms,
                length_ms: inst.length_ms,
                output_gain_db: inst.output_gain_db,
                note_off_decay_ms: inst.note_off_decay_ms,
                note_off_enabled: inst.note_off_enabled,
                pitch_to_note: inst.pitch_to_note,
                key_min: inst.key_min,
                key_max: inst.key_max,
                midi_channel: inst.midi_channel,
                muted: inst.muted,
                soloed: inst.soloed,
                global_amp_env: (&inst.global_amp_env).into(),
            })
            .collect(),
    }
}

pub fn config_to_kit(config: &KitConfig, sample_rate: f32) -> crate::kick::dsp::Kit {
    use crate::kick::dsp::{
        INSTRUMENTS_PER_KIT, Kit, LAYERS_PER_INSTRUMENT, OSCILLATORS_PER_LAYER,
    };

    let instrument_count = config.instruments.len().clamp(1, INSTRUMENTS_PER_KIT);
    let mut kit = Kit::with_instruments(sample_rate, instrument_count);
    kit.humanizer_velocity = config.humanizer_velocity;
    kit.humanizer_timing_ms = config.humanizer_timing_ms;

    for (inst_idx, inst_cfg) in config
        .instruments
        .iter()
        .enumerate()
        .take(INSTRUMENTS_PER_KIT)
    {
        let inst = &mut kit.instruments[inst_idx];
        inst.length_ms = inst_cfg.length_ms;
        inst.output_gain_db = inst_cfg.output_gain_db;
        inst.note_off_decay_ms = inst_cfg.note_off_decay_ms;
        inst.pitch_to_note = inst_cfg.pitch_to_note;
        inst.key_min = inst_cfg.key_min;
        inst.key_max = inst_cfg.key_max;
        inst.midi_channel = inst_cfg.midi_channel;
        inst.muted = inst_cfg.muted;
        inst.soloed = inst_cfg.soloed;
        inst.master_filter_type = kick_filter_type(inst_cfg.master_filter_type);
        inst.master_filter_cutoff_hz = inst_cfg.master_filter_cutoff_hz;
        inst.master_filter_q = inst_cfg.master_filter_q;
        inst.master_distortion = crate::kick::dsp::distortion::Distortion::new(
            DistortionType::from_u8(inst_cfg.master_distortion_type),
            inst_cfg.master_distortion_drive,
        );
        inst.master_distortion.input_limit = inst_cfg.master_distortion_input_limit;
        inst.master_distortion.output_limit = inst_cfg.master_distortion_output_limit;
        inst.master_distortion.volume_env = Envelope::flat(1.0);
        inst.master_limiter.threshold_db = inst_cfg.master_limiter_threshold_db;
        inst.master_limiter.release_ms = inst_cfg.master_limiter_release_ms;
        inst.note_off_enabled = inst_cfg.note_off_enabled;
        inst.global_amp_env = (&inst_cfg.global_amp_env).into();
        inst.name = inst_cfg.name.clone();

        for (layer_idx, layer_cfg) in inst_cfg
            .layers
            .iter()
            .enumerate()
            .take(LAYERS_PER_INSTRUMENT)
        {
            let layer = &mut inst.layers[layer_idx];
            layer.enabled = layer_cfg.enabled;
            layer.amplitude = layer_cfg.amplitude;
            layer.filter_type = kick_filter_type(layer_cfg.filter_type);
            layer.filter_cutoff_hz = layer_cfg.filter_cutoff_hz;
            layer.filter_q = layer_cfg.filter_q;
            layer.distortion = crate::kick::dsp::distortion::Distortion::new(
                DistortionType::from_u8(layer_cfg.distortion_type),
                layer_cfg.distortion_drive,
            );
            layer.distortion.volume_env = Envelope::flat(1.0);
            for (i, &v) in layer_cfg
                .fm_routing
                .iter()
                .enumerate()
                .take(OSCILLATORS_PER_LAYER)
            {
                layer.fm_routing[i] = v;
            }

            for (osc_idx, osc_cfg) in layer_cfg
                .oscillators
                .iter()
                .enumerate()
                .take(OSCILLATORS_PER_LAYER)
            {
                let osc = &mut layer.oscillators[osc_idx];
                oscillator::set_waveform(osc, Waveform::from_u8(osc_cfg.waveform));
                osc.set_base_freq_hz(osc_cfg.base_freq_hz);
                osc.set_amplitude(osc_cfg.amplitude);
                osc.set_initial_phase(osc_cfg.initial_phase);
                osc.set_fm_amount(osc_cfg.fm_amount);
                osc.set_pitch_to_note(osc_cfg.pitch_to_note);
                osc.set_filter_type(kick_filter_type(osc_cfg.filter_type));
                osc.set_filter_cutoff_hz(osc_cfg.filter_cutoff_hz);
                osc.set_filter_q(osc_cfg.filter_q);
                osc.set_distortion(Some(crate::kick::dsp::distortion::Distortion::new(
                    DistortionType::from_u8(osc_cfg.distortion_type),
                    osc_cfg.distortion_drive,
                )));
                if let Some(ref data_b64) = osc_cfg.sample_data
                    && let Ok(bytes) = {
                        use base64::{Engine as _, engine::general_purpose};
                        general_purpose::STANDARD.decode(data_b64)
                    }
                {
                    let samples: Vec<f32> = bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                        .collect();
                    oscillator::set_sample_buffer(
                        osc,
                        Some(crate::kick::dsp::oscillator::SampleBuffer::new(
                            samples,
                            osc_cfg.sample_rate,
                        )),
                    );
                }
                osc.set_pitch_env(Some((&osc_cfg.pitch_env).into()));
                osc.set_amp_env(Some((&osc_cfg.amp_env).into()));
                osc.set_filter_cutoff_env(Some((&osc_cfg.filter_cutoff_env).into()));
                osc.set_filter_q_env(Some((&osc_cfg.filter_q_env).into()));
                osc.set_pitch_shift_env(Some((&osc_cfg.pitch_shift_env).into()));
                osc.set_freq_env(Some((&osc_cfg.freq_env).into()));
                osc.set_freq_env_mode(FreqEnvMode::from_u8(osc_cfg.freq_env_mode));
            }

            let noise_cfg = &layer_cfg.noise;
            layer.noise.noise_type = NoiseType::from_u8(noise_cfg.noise_type);
            layer.noise.amplitude = noise_cfg.amplitude;
            layer.noise.density = noise_cfg.density;
            layer.noise.filter_type = kick_filter_type(noise_cfg.filter_type);
            layer.noise.filter_cutoff_hz = noise_cfg.filter_cutoff_hz;
            layer.noise.filter_q = noise_cfg.filter_q;
            layer.noise.amp_env = (&noise_cfg.amp_env).into();
            layer.noise.density_env = (&noise_cfg.density_env).into();
        }
    }

    kit.update_solo_state();
    kit
}

unsafe extern "C-unwind" fn ext_gui_is_api_supported(
    _plugin: *const clap_plugin,
    api: *const c_char,
    _is_floating: bool,
) -> bool {
    if api.is_null() {
        return false;
    }
    let api = unsafe { CStr::from_ptr(api) };
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    {
        api == CLAP_WINDOW_API_X11
    }
    #[cfg(target_os = "windows")]
    {
        api == CLAP_WINDOW_API_WIN32
    }
    #[cfg(target_os = "macos")]
    {
        api == CLAP_WINDOW_API_COCOA
    }
}

unsafe extern "C-unwind" fn ext_gui_get_preferred_api(
    _plugin: *const clap_plugin,
    api: *mut *const c_char,
    _is_floating: *mut bool,
) -> bool {
    if api.is_null() {
        return false;
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
    {
        unsafe { *api = CLAP_WINDOW_API_X11.as_ptr() };
        true
    }
    #[cfg(target_os = "windows")]
    {
        unsafe { *api = CLAP_WINDOW_API_WIN32.as_ptr() };
        true
    }
    #[cfg(target_os = "macos")]
    {
        unsafe { *api = CLAP_WINDOW_API_COCOA.as_ptr() };
        true
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "macos",
        target_os = "windows"
    )))]
    {
        false
    }
}

unsafe extern "C-unwind" fn ext_gui_create(
    plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    if plugin.is_null() || api.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let api = unsafe { CStr::from_ptr(api) };
    inst.gui_bridge
        .lock()
        .create(inst.shared.clone(), api, is_floating)
}

unsafe extern "C-unwind" fn ext_gui_destroy(plugin: *const clap_plugin) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    inst.gui_bridge.lock().destroy();
}

unsafe extern "C-unwind" fn ext_gui_set_scale(_plugin: *const clap_plugin, _scale: f64) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_gui_get_size(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    if plugin.is_null() || width.is_null() || height.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let (w, h) = inst.gui_bridge.lock().size();
    unsafe {
        *width = w;
        *height = h;
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_can_resize(_plugin: *const clap_plugin) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_gui_get_resize_hints(
    _plugin: *const clap_plugin,
    hints: *mut clap_gui_resize_hints,
) -> bool {
    if hints.is_null() {
        return false;
    }
    unsafe {
        (*hints).can_resize_horizontally = false;
        (*hints).can_resize_vertically = false;
        (*hints).preserve_aspect_ratio = false;
        (*hints).aspect_ratio_width = 1;
        (*hints).aspect_ratio_height = 1;
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_adjust_size(
    _plugin: *const clap_plugin,
    _width: *mut u32,
    _height: *mut u32,
) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_gui_set_size(
    _plugin: *const clap_plugin,
    _width: u32,
    _height: u32,
) -> bool {
    false
}

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd"
))]
unsafe extern "C-unwind" fn ext_gui_set_parent(
    plugin: *const clap_plugin,
    window: *const clap_window,
) -> bool {
    if plugin.is_null() || window.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let window = unsafe { &*window };
    let api = unsafe { CStr::from_ptr(window.api) };
    let parent = if api == CLAP_WINDOW_API_X11 {
        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
        {
            Some(crate::kick::gui::ParentWindowHandle::X11(unsafe {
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
            Some(crate::kick::gui::ParentWindowHandle::Win32(unsafe {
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
            Some(crate::kick::gui::ParentWindowHandle::Cocoa(unsafe {
                window.clap_window__.cocoa
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    } else {
        None
    };
    match parent {
        Some(p) => inst.gui_bridge.lock().set_parent(inst.shared.clone(), p),
        None => false,
    }
}

unsafe extern "C-unwind" fn ext_gui_set_transient(
    _plugin: *const clap_plugin,
    _window: *const clap_window,
) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_gui_suggest_title(
    _plugin: *const clap_plugin,
    _title: *const c_char,
) {
}

unsafe extern "C-unwind" fn ext_gui_show(plugin: *const clap_plugin) -> bool {
    if plugin.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    inst.gui_bridge.lock().show()
}

unsafe extern "C-unwind" fn ext_gui_hide(plugin: *const clap_plugin) -> bool {
    if plugin.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    inst.gui_bridge.lock().hide(inst.shared.clone())
}

static GUI_EXT: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(ext_gui_is_api_supported),
    get_preferred_api: Some(ext_gui_get_preferred_api),
    create: Some(ext_gui_create),
    destroy: Some(ext_gui_destroy),
    set_scale: Some(ext_gui_set_scale),
    get_size: Some(ext_gui_get_size),
    can_resize: Some(ext_gui_can_resize),
    get_resize_hints: Some(ext_gui_get_resize_hints),
    adjust_size: Some(ext_gui_adjust_size),
    set_size: Some(ext_gui_set_size),
    set_parent: Some(ext_gui_set_parent),
    set_transient: Some(ext_gui_set_transient),
    suggest_title: Some(ext_gui_suggest_title),
    show: Some(ext_gui_show),
    hide: Some(ext_gui_hide),
};

unsafe extern "C-unwind" fn plugin_get_extension(
    _plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    if id.is_null() {
        return null();
    }
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        return &AUDIO_PORTS_EXT as *const _ as *const c_void;
    }
    if id == CLAP_EXT_NOTE_PORTS {
        return &NOTE_PORTS_EXT as *const _ as *const c_void;
    }
    if id == CLAP_EXT_NOTE_NAME {
        return &NOTE_NAME_EXT as *const _ as *const c_void;
    }
    if id == CLAP_EXT_PARAMS {
        return &PARAMS_EXT as *const _ as *const c_void;
    }
    if id == CLAP_EXT_STATE {
        return &STATE_EXT as *const _ as *const c_void;
    }
    if id == CLAP_EXT_TAIL {
        return &TAIL_EXT as *const _ as *const c_void;
    }
    if id == CLAP_EXT_GUI {
        return &GUI_EXT as *const _ as *const c_void;
    }
    null()
}

/// # Safety
///
/// `host` and `plugin_id` must be valid pointers suitable for the CLAP plugin
/// factory `create_plugin` callback. The returned plugin pointer must be handled
/// according to the CLAP lifetime rules.
pub unsafe fn create_plugin(
    host: *const clap_host,
    plugin_id: *const c_char,
) -> *const clap_plugin {
    if host.is_null() || plugin_id.is_null() {
        return null();
    }
    let requested = unsafe { CStr::from_ptr(plugin_id) };
    if requested != unsafe { CStr::from_ptr(PLUGIN_ID.as_ptr().cast()) } {
        return null();
    }
    let shared = Arc::new(SharedState::new(host));
    let bus_data =
        bus::PluginSharedData::new(bus::PluginType::Kick).with_fft(bus::FftData::default());
    let instance = Box::new(Instance::new_with_shared_and_bus(
        host, PORTS, shared, bus_data,
    ));
    let plugin = Box::new(clap_plugin {
        desc: &raw const DESCRIPTOR.0,
        plugin_data: Box::into_raw(instance).cast(),
        init: Some(
            crate::common::clap_harness::plugin_init::<SharedState, AudioProcessor, GuiBridge, ()>,
        ),
        destroy: Some(
            crate::common::clap_harness::plugin_destroy::<SharedState, AudioProcessor, GuiBridge, ()>,
        ),
        activate: Some(
            crate::common::clap_harness::plugin_activate::<
                SharedState,
                AudioProcessor,
                GuiBridge,
                (),
            >,
        ),
        deactivate: Some(
            crate::common::clap_harness::plugin_deactivate::<
                SharedState,
                AudioProcessor,
                GuiBridge,
                (),
            >,
        ),
        start_processing: Some(
            crate::common::clap_harness::plugin_start_processing::<
                SharedState,
                AudioProcessor,
                GuiBridge,
                (),
            >,
        ),
        stop_processing: Some(
            crate::common::clap_harness::plugin_stop_processing::<
                SharedState,
                AudioProcessor,
                GuiBridge,
                (),
            >,
        ),
        reset: Some(
            crate::common::clap_harness::plugin_reset::<SharedState, AudioProcessor, GuiBridge, ()>,
        ),
        process: Some(
            crate::common::clap_harness::plugin_process::<SharedState, AudioProcessor, GuiBridge, ()>,
        ),
        get_extension: Some(plugin_get_extension),
        on_main_thread: Some(
            crate::common::clap_harness::plugin_on_main_thread::<
                SharedState,
                AudioProcessor,
                GuiBridge,
                (),
            >,
        ),
    });
    Box::into_raw(plugin)
}

const PORTS: crate::common::clap_harness::PortConfig = crate::common::clap_harness::PortConfig {
    inputs: crate::mono_single!("in"),
    outputs: crate::mono_single!("out"),
};

/// # Safety
///
/// The returned pointer is valid for the lifetime of the program and points to
/// a static CLAP plugin descriptor.
pub const unsafe fn descriptor_ptr() -> *const clap_plugin_descriptor {
    &DESCRIPTOR.0
}

impl crate::common::clap_harness::GuiHooks<SharedState> for GuiBridge {
    type Parent = crate::kick::gui::ParentWindowHandle;

    fn is_api_supported(api: &CStr, is_floating: bool) -> bool {
        crate::kick::gui::is_api_supported(api, is_floating)
    }

    fn preferred_api() -> &'static CStr {
        crate::kick::gui::preferred_api()
    }

    fn editor_size() -> (u32, u32) {
        (
            crate::kick::gui::EDITOR_WIDTH,
            crate::kick::gui::EDITOR_HEIGHT,
        )
    }

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd"
    ))]
    fn parent_from_window(window: &clap_window, api: &CStr) -> Option<Self::Parent> {
        use maolan_clap::ffi::{CLAP_WINDOW_API_COCOA, CLAP_WINDOW_API_WIN32, CLAP_WINDOW_API_X11};
        if api == CLAP_WINDOW_API_X11 {
            #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
            {
                Some(crate::kick::gui::ParentWindowHandle::X11(unsafe {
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
                Some(crate::kick::gui::ParentWindowHandle::Win32(unsafe {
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
                Some(crate::kick::gui::ParentWindowHandle::Cocoa(unsafe {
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

    fn create(&mut self, shared: Arc<SharedState>, api: &CStr, is_floating: bool) -> bool {
        GuiBridge::create(self, shared, api, is_floating)
    }

    fn destroy(&mut self) {
        GuiBridge::destroy(self)
    }

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd"
    ))]
    fn set_parent(&mut self, shared: Arc<SharedState>, parent: Self::Parent) -> bool {
        GuiBridge::set_parent(self, shared, parent)
    }

    fn show(&mut self) -> bool {
        GuiBridge::show(self)
    }

    fn hide(&mut self, shared: Arc<SharedState>) -> bool {
        GuiBridge::hide(self, shared)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SharedState, apply_params_to_synth, build_note_names, config_to_kit,
        handle_midi_note_message, kit_to_config, sync_params_from_kit_config, update_held_peak_db,
    };
    use crate::kick::{
        dsp::{KickSynthesizer, Kit},
        params::{ParamId, ParamStore, ParamType},
        state::{InstrumentConfig, KitConfig, KitState},
    };

    const CLAP_IPC_SCRATCH_SIZE: usize = 65_536;

    #[test]
    fn kit_state_roundtrip_preserves_instrument_names() {
        let mut kit = Kit::new(48_000.0);
        kit.instruments[0].name = "Sub Thump".to_string();
        kit.instruments[1].name = "Click Layer".to_string();

        let state = KitState::from_runtime(&ParamStore::default(), &kit_to_config(&kit));
        let bytes = state.to_bytes().expect("serialize state");
        assert!(bytes.len() < CLAP_IPC_SCRATCH_SIZE);
        let restored = KitState::from_bytes(&bytes).expect("deserialize state");
        let restored_kit = config_to_kit(&restored.kit, 48_000.0);

        assert_eq!(restored_kit.instruments[0].name, "Sub Thump");
        assert_eq!(restored_kit.instruments[1].name, "Click Layer");
    }

    #[test]
    fn config_to_kit_defaults_missing_instruments_without_shifting_names() {
        let config = KitConfig {
            instruments: vec![crate::kick::state::InstrumentConfig {
                name: "Only One".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let kit = config_to_kit(&config, 48_000.0);

        assert_eq!(kit.instruments.len(), 1);
        assert_eq!(kit.instruments[0].name, "Only One");
    }

    #[test]
    fn kit_state_omits_default_params_but_preserves_non_default_params() {
        let params = ParamStore::default();
        let gain = ParamId::new(0, ParamType::MasterOutputGain);
        params.set(gain, 3.0);

        let state = KitState::from_runtime(&params, &kit_to_config(&Kit::new(48_000.0)));
        assert_eq!(state.params.len(), 1);

        let restored_params = ParamStore::default();
        state.apply_params(&restored_params);

        assert_eq!(restored_params.get(gain), 3.0);
    }

    #[test]
    fn kick_default_source_amps_only_enable_layer0_osc0() {
        let params = ParamStore::default();
        let source_amp_params = [
            (ParamType::Osc0Amp, 1.0),
            (ParamType::Osc1Amp, 0.0),
            (ParamType::NoiseAmp, 0.0),
            (ParamType::Layer1Osc0Amp, 0.0),
            (ParamType::Layer1Osc1Amp, 0.0),
            (ParamType::Layer1NoiseAmp, 0.0),
            (ParamType::Layer2Osc0Amp, 0.0),
            (ParamType::Layer2Osc1Amp, 0.0),
            (ParamType::Layer2NoiseAmp, 0.0),
        ];

        for (ty, expected) in source_amp_params {
            assert_eq!(params.get(ParamId::new(0, ty)), expected);
        }
    }

    #[test]
    fn kick_default_kit_only_enables_layer0_osc0_source() {
        let kit = Kit::new(48_000.0);
        let inst = &kit.instruments[0];

        for (layer_idx, layer) in inst.layers.iter().enumerate() {
            for (osc_idx, osc) in layer.oscillators.iter().enumerate() {
                let expected = if layer_idx == 0 && osc_idx == 0 {
                    1.0
                } else {
                    0.0
                };
                assert_eq!(osc.amplitude(), expected);
                assert_eq!(osc.base_freq_hz(), 1000.0);
            }
            assert_eq!(layer.noise.amplitude, 0.0);
        }
    }

    #[test]
    fn raw_midi_note_on_triggers_kick_audio() {
        let mut synth = KickSynthesizer::new(48_000.0);
        handle_midi_note_message(&mut synth, [0x90, 60, 127]);

        let mut out = vec![0.0f32; 512];
        synth.read(&mut out);

        let peak = out
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak > 0.0, "raw MIDI note-on should produce audio");
    }

    #[test]
    fn restoring_amp_envelope_keeps_default_frequency_neutral() {
        let mut kit = Kit::new(48_000.0);
        let osc = &mut kit.instruments[0].layers[0].oscillators[0];
        osc.set_amp_env(Some(crate::kick::dsp::Envelope::new(vec![
            crate::kick::dsp::envelope::EnvPoint::new(0.0, 1.0),
            crate::kick::dsp::envelope::EnvPoint::new(1.0, 0.5),
        ])));

        let restored = config_to_kit(&kit_to_config(&kit), 48_000.0);
        let osc = &restored.instruments[0].layers[0].oscillators[0];
        assert_eq!(osc.base_freq_hz(), 1000.0);

        let mut osc = osc.clone();
        let mut buf = vec![0.0f32; 480];
        osc.render(&mut buf, 480, None);
        let crossings = buf
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        assert!(
            (9..=11).contains(&crossings),
            "expected about 10 cycles at 1kHz over 10ms, got {crossings}"
        );
    }

    #[test]
    fn restore_syncs_kit_frequency_into_params_when_param_is_not_serialized() {
        let mut kit = Kit::new(48_000.0);
        kit.instruments[0].layers[0].oscillators[0].set_base_freq_hz(1234.0);
        let state = KitState::from_runtime(&ParamStore::default(), &kit_to_config(&kit));
        assert!(!state.params.contains_key("Osc 0 Freq"));

        let restored_params = ParamStore::default();
        restored_params.set(ParamId::new(0, ParamType::Osc0Freq), 20.0);
        sync_params_from_kit_config(&restored_params, &state.kit);
        state.apply_param_overrides(&restored_params);

        assert_eq!(
            restored_params.get(ParamId::new(0, ParamType::Osc0Freq)),
            1234.0
        );
    }

    #[test]
    fn state_roundtrip_preserves_oscillator_frequency() {
        let params = ParamStore::default();
        let freq_id = ParamId::new(0, ParamType::Osc0Freq);
        params.set(freq_id, 1500.0);

        let mut synth = KickSynthesizer::new(48_000.0);
        apply_params_to_synth(&mut synth, &params);

        let state = KitState::from_runtime(&params, &kit_to_config(&synth.kit));
        let bytes = state.to_bytes().expect("serialize state");
        let restored_state = KitState::from_bytes(&bytes).expect("deserialize state");

        let restored_params = ParamStore::default();
        sync_params_from_kit_config(&restored_params, &restored_state.kit);
        restored_state.apply_param_overrides(&restored_params);

        let mut restored_synth = KickSynthesizer::new(48_000.0);
        apply_params_to_synth(&mut restored_synth, &restored_params);

        assert_eq!(
            restored_synth.kit.instruments[0].layers[0].oscillators[0].base_freq_hz(),
            1500.0
        );
    }

    #[test]
    fn state_roundtrip_preserves_default_frequency() {
        let params = ParamStore::default();
        let mut synth = KickSynthesizer::new(48_000.0);
        apply_params_to_synth(&mut synth, &params);

        let state = KitState::from_runtime(&params, &kit_to_config(&synth.kit));
        let bytes = state.to_bytes().expect("serialize state");
        let restored_state = KitState::from_bytes(&bytes).expect("deserialize state");

        let restored_params = ParamStore::default();
        sync_params_from_kit_config(&restored_params, &restored_state.kit);
        restored_state.apply_param_overrides(&restored_params);

        let mut restored_synth = KickSynthesizer::new(48_000.0);
        apply_params_to_synth(&mut restored_synth, &restored_params);

        assert_eq!(
            restored_synth.kit.instruments[0].layers[0].oscillators[0].base_freq_hz(),
            1000.0
        );
    }

    #[test]
    fn state_roundtrip_preserves_rendered_pitch() {
        // Regression test for the pitch-envelope default bug: an empty
        // deserialized pitch envelope collapsed the oscillator frequency to
        // the 0.1 Hz minimum, so the rendered output had no zero crossings.
        //
        // Note: we convert the restored KitConfig back to a Kit directly
        // (without apply_params_to_synth) because re-applying parameters
        // resets the oscillator and clears the pitch envelope, masking the
        // serialization bug that occurs during normal state load.
        const SAMPLE_RATE: f32 = 48_000.0;

        let params = ParamStore::default();
        let mut synth = KickSynthesizer::new(SAMPLE_RATE);
        apply_params_to_synth(&mut synth, &params);

        let state = KitState::from_runtime(&params, &kit_to_config(&synth.kit));
        let bytes = state.to_bytes().expect("serialize state");
        let restored_state = KitState::from_bytes(&bytes).expect("deserialize state");

        let restored_kit = config_to_kit(&restored_state.kit, SAMPLE_RATE);
        let mut osc = restored_kit.instruments[0].layers[0].oscillators[0].clone();
        let mut buf = vec![0.0f32; 480];
        osc.render(&mut buf, 480, None);

        let crossings = buf
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();

        // 1 kHz sine over 10 ms -> 10 cycles -> ~10 positive-going zero crossings.
        // A collapsed pitch envelope produces essentially none.
        assert!(
            (9..=11).contains(&crossings),
            "expected about 10 cycles at 1 kHz over 10 ms, got {crossings}"
        );
    }

    #[test]
    fn empty_deserialized_pitch_env_recovers_to_unity() {
        // Sessions saved with the old serialization bug may contain an
        // explicit empty pitch envelope. Loading that must not collapse the
        // oscillator to 0.1 Hz.
        const SAMPLE_RATE: f32 = 48_000.0;
        let mut kit_cfg = KitConfig {
            instruments: vec![InstrumentConfig::default()],
            ..Default::default()
        };
        kit_cfg.instruments[0].layers[0].oscillators[0]
            .pitch_env
            .points
            .clear();

        let restored_kit = config_to_kit(&kit_cfg, SAMPLE_RATE);
        let mut osc = restored_kit.instruments[0].layers[0].oscillators[0].clone();
        let mut buf = vec![0.0f32; 480];
        osc.render(&mut buf, 480, None);

        let crossings = buf
            .windows(2)
            .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
            .count();
        assert!(
            (9..=11).contains(&crossings),
            "expected about 10 cycles at 1 kHz over 10 ms, got {crossings}"
        );
    }

    #[test]
    fn first_trigger_output_is_not_attacked_by_filter_ramp() {
        // Regression test for the SVF filter reset bug: after reset the filter
        // coefficients g/k were left at zero, so prepare_block() interpolated
        // the cutoff from 0 Hz over the entire render block. The first trigger
        // therefore started near silence and had much lower RMS than later
        // triggers.
        const SAMPLE_RATE: f32 = 48_000.0;
        let params = ParamStore::default();
        let mut synth = KickSynthesizer::new(SAMPLE_RATE);
        apply_params_to_synth(&mut synth, &params);

        synth.trigger(0, 60, 1.0);
        let num_samples = synth.num_samples(0);
        let mut out = vec![0.0f32; num_samples];
        synth.read_instrument(0, &mut out);

        let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len().max(1) as f32).sqrt();
        let first_10ms_peak = out[..480.min(out.len())]
            .iter()
            .fold(0.0f32, |a, &b| a.max(b.abs()));

        // A sustained 1 kHz sine at unity amplitude has RMS ~0.707. With the
        // ramp bug the first trigger RMS was ~0.45 and the first 10 ms peak
        // was essentially zero.
        assert!(
            rms > 0.55,
            "expected first-trigger RMS above 0.55, got {rms}"
        );
        assert!(
            first_10ms_peak > 0.5,
            "expected first 10 ms peak above 0.5, got {first_10ms_peak}"
        );
    }

    #[test]
    fn note_names_follow_named_instrument_key_ranges() {
        let shared = SharedState::new(std::ptr::null());
        {
            let mut kit = shared.kit.lock();
            kit.instruments
                .push(crate::kick::dsp::Instrument::new(48_000.0));
            kit.instruments[0].name = "Sub".to_string();
            kit.instruments[1].name = "Click".to_string();
        }
        shared
            .params
            .set(ParamId::new(0, ParamType::MasterKeyMin), 36.0);
        shared
            .params
            .set(ParamId::new(0, ParamType::MasterKeyMax), 36.0);
        shared
            .params
            .set(ParamId::new(1, ParamType::MasterKeyMin), 36.0);
        shared
            .params
            .set(ParamId::new(1, ParamType::MasterKeyMax), 38.0);

        let names = build_note_names(&shared);

        assert!(names.contains(&(36, "Sub / Click".to_string())));
        assert!(names.contains(&(37, "Click".to_string())));
        assert!(names.contains(&(38, "Click".to_string())));
        assert!(!names.iter().any(|(note, _)| *note == 35));
    }

    /// Regression test for a saved drums kick session. The saved state stores
    /// "Filter Type" as a FilterType enum value, but the DSP used to interpret
    /// it with a different scale (0=lowpass, 1=highpass, 2=bandpass). For this
    /// session that turned a GUI lowpass selection into a 20 kHz highpass,
    /// leaving only a tiny residual signal. After the fix every note in the
    /// drum clip must trigger full-scale audible output.
    #[test]
    fn drums_session_filter_type_maps_to_lowpass_not_highpass() {
        use crate::common::filter::FilterType;

        const SAMPLE_RATE: f32 = 48_000.0;
        const STATE_BYTES: &[u8] = include_bytes!("../../tests/fixtures/kick_drums_state.bin");

        let state = KitState::from_bytes(STATE_BYTES).expect("deserialize drums kick state");
        let params = ParamStore::default();
        sync_params_from_kit_config(&params, &state.kit);
        state.apply_param_overrides(&params);

        let mut synth = KickSynthesizer::new(SAMPLE_RATE);
        apply_params_to_synth(&mut synth, &params);

        let inst = &synth.kit.instruments[0];
        assert_eq!(inst.master_filter_type, FilterType::Lowpass);
        assert_eq!(inst.layers[0].filter_type, FilterType::Lowpass);
        assert_eq!(
            inst.layers[0].oscillators[0].filter_type(),
            FilterType::Lowpass
        );

        for note in [35_u8, 36, 60] {
            let mut out = vec![0.0f32; 4_800];
            synth.trigger(0, note, 1.0);
            synth.read_instrument(0, &mut out);

            let peak = out
                .iter()
                .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
            assert!(
                peak > 0.5,
                "note {note} should be near full scale after fix, got peak {peak}"
            );

            let crossings = out
                .windows(2)
                .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
                .count();
            assert!(
                crossings >= 4,
                "note {note} should have audible cycles, got {crossings} zero crossings"
            );
        }
    }

    #[test]
    fn held_peak_meter_attacks_instantly_and_decays_smoothly() {
        assert_eq!(update_held_peak_db(-90.0, 0.0, 10.0), 0.0);
        assert_eq!(update_held_peak_db(0.0, -6.0, 10.0), -6.0);
        assert_eq!(update_held_peak_db(0.0, -90.0, 10.0), -10.0);
        assert_eq!(update_held_peak_db(-10.0, -90.0, 5.0), -15.0);
    }

    /// Regression test for the save/reload silence reported after the filter
    /// type fix: a freshly created kick, saved and restored, must still
    /// trigger audible audio.
    #[test]
    fn default_state_roundtrip_still_triggers_audio() {
        const SAMPLE_RATE: f32 = 48_000.0;

        let shared = SharedState::new(std::ptr::null());
        let params = &shared.params;
        {
            let mut kit = shared.kit.lock();
            let mut synth = KickSynthesizer::new(SAMPLE_RATE);
            synth.kit = kit.clone();
            apply_params_to_synth(&mut synth, params);
            *kit = synth.kit;
        }

        let state = KitState::from_runtime(params, &kit_to_config(&shared.kit.lock()));
        let bytes = state.to_bytes().expect("serialize state");
        let restored_state = KitState::from_bytes(&bytes).expect("deserialize state");

        let restored_params = ParamStore::default();
        sync_params_from_kit_config(&restored_params, &restored_state.kit);
        restored_state.apply_param_overrides(&restored_params);

        let mut restored_synth = KickSynthesizer::new(SAMPLE_RATE);
        apply_params_to_synth(&mut restored_synth, &restored_params);

        restored_synth.trigger(0, 60, 1.0);
        let mut out = vec![0.0f32; 4_800];
        restored_synth.read_instrument(0, &mut out);

        let peak = out
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            peak > 0.5,
            "restored default kick should produce near-full-scale audio, got peak {peak}"
        );
    }

    /// Regression test for the save/reload silence caused by `ext_state_load`
    /// building the kit from `KitConfig` without re-applying parameter
    /// overrides. The bundled drums fixture has a kit config whose filter type
    /// disagrees with the saved params map; the load path must honour the
    /// params and produce full-scale output.
    #[test]
    fn state_load_kit_build_honours_param_overrides() {
        use crate::common::filter::FilterType;

        const SAMPLE_RATE: f32 = 48_000.0;
        const STATE_BYTES: &[u8] = include_bytes!("../../tests/fixtures/kick_drums_state.bin");

        let state = KitState::from_bytes(STATE_BYTES).expect("deserialize drums kick state");

        // This mirrors the fixed `ext_state_load` path:
        //   sync -> apply overrides -> config_to_kit -> apply_params_to_synth
        let params = ParamStore::default();
        sync_params_from_kit_config(&params, &state.kit);
        state.apply_param_overrides(&params);

        let mut synth = KickSynthesizer::new(SAMPLE_RATE);
        synth.kit = config_to_kit(&state.kit, SAMPLE_RATE);
        apply_params_to_synth(&mut synth, &params);

        let inst = &synth.kit.instruments[0];
        assert_eq!(inst.master_filter_type, FilterType::Lowpass);
        assert_eq!(inst.layers[0].filter_type, FilterType::Lowpass);

        synth.trigger(0, 36, 1.0);
        let mut out = vec![0.0f32; 4_800];
        synth.read_instrument(0, &mut out);

        let peak = out
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            peak > 0.5,
            "state-load kit must honour param overrides and produce audio, got peak {peak}"
        );
    }

    /// Full-state presets must survive a save/load round trip through the
    /// shared preset envelope: parameter values and the kit config (including
    /// instrument names) are restored via the same path as session state-load.
    #[test]
    fn preset_provider_round_trip_preserves_params_and_kit() {
        use crate::common::preset::PresetProvider;
        use crate::kick::params::sanitize_param_value;

        let dir = std::env::temp_dir().join(format!(
            "maolan-kick-preset-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("round-trip.mpreset");

        let gain_id = ParamId::new(0, ParamType::MasterOutputGain);
        let gain_value = 3.0;

        let shared = SharedState::new(std::ptr::null());
        shared.params.set(gain_id, gain_value);
        shared.kit.lock().instruments[0].name = "Preset Kick".to_string();
        shared.save_preset(&path).expect("save preset");

        let fresh = SharedState::new(std::ptr::null());
        fresh.load_preset(&path).expect("load preset");

        assert_eq!(
            fresh.params.get(gain_id),
            sanitize_param_value(gain_id, gain_value)
        );
        assert_eq!(fresh.kit.lock().instruments[0].name, "Preset Kick");

        std::fs::remove_dir_all(&dir).ok();
    }
}
