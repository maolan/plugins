use std::{
    ffi::{CStr, c_char, c_void},
    sync::atomic::Ordering,
};

use maolan_clap::{
    ffi::{
        CLAP_EXT_AUDIO_PORTS, CLAP_EXT_GUI, CLAP_EXT_PARAMS, CLAP_EXT_STATE, CLAP_EXT_TAIL,
        CLAP_PLUGIN_FEATURE_AUDIO_EFFECT, CLAP_PLUGIN_FEATURE_MONO, CLAP_PLUGIN_FEATURE_STEREO,
        CLAP_PLUGIN_FEATURE_TRANSIENT_SHAPER, CLAP_PROCESS_CONTINUE, CLAP_VERSION, clap_host,
        clap_plugin, clap_plugin_descriptor, clap_process_status,
    },
    process::Process,
};

use crate::common::clap_harness::{
    DescriptorMeta, ParamHost, ParamSharedState, ParamSpec, PortConfig, Processor, SharedBase,
    StateHooks,
};
use crate::common::spectrum::{DEFAULT_SPECTRUM_BINS, StereoSpectrumAnalyzer};
use crate::common::{SharedStateExt, apply_param_events, emit_pending_param_events_to_host};
use crate::transient::{
    dsp::{BandParams, MultibandTransient, TransientParams},
    gui::GuiBridge,
    params::{PARAMS, ParamId, sanitize_param_value},
    state::{PluginState, STATE_HEADER_PREFIX},
};
use crate::{
    clap_audio_ports_ext, clap_create_fn, clap_descriptor, clap_gui_ext, clap_params_ext,
    clap_state_ext, clap_tail_ext, mono_pair,
};

const PLUGIN_ID: &[u8] = b"rs.maolan.transient\0";
const PLUGIN_NAME: &[u8] = b"Maolan Transient\0";
const PLUGIN_VENDOR: &[u8] = b"Maolan\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Dynamic four-band transient shaper\0";
const FEATURE_AUDIO_EFFECT: *const c_char = CLAP_PLUGIN_FEATURE_AUDIO_EFFECT.as_ptr();
const FEATURE_TRANSIENT_SHAPER: *const c_char = CLAP_PLUGIN_FEATURE_TRANSIENT_SHAPER.as_ptr();
const FEATURE_MONO: *const c_char = CLAP_PLUGIN_FEATURE_MONO.as_ptr();
const FEATURE_STEREO: *const c_char = CLAP_PLUGIN_FEATURE_STEREO.as_ptr();
const FEATURE_PTRS: &[*const c_char] = &[
    FEATURE_AUDIO_EFFECT,
    FEATURE_TRANSIENT_SHAPER,
    FEATURE_MONO,
    FEATURE_STEREO,
    std::ptr::null(),
];

static META: DescriptorMeta = DescriptorMeta {
    id: PLUGIN_ID,
    name: PLUGIN_NAME,
    vendor: PLUGIN_VENDOR,
    url: PLUGIN_URL,
    version: PLUGIN_VERSION,
    description: PLUGIN_DESCRIPTION,
    features: FEATURE_PTRS,
};

clap_descriptor!(META);

#[derive(Debug)]
pub struct SharedState {
    core: ParamSharedState<ParamId>,
    pub channels: std::sync::atomic::AtomicU32,
    input_level_left_db: portable_atomic::AtomicF32,
    input_level_right_db: portable_atomic::AtomicF32,
    output_level_left_db: portable_atomic::AtomicF32,
    output_level_right_db: portable_atomic::AtomicF32,
    spectrum_db: crate::common::spectrum::SharedSpectrum<DEFAULT_SPECTRUM_BINS>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            core: ParamSharedState::default(),
            channels: std::sync::atomic::AtomicU32::new(1),
            input_level_left_db: portable_atomic::AtomicF32::new(-90.0),
            input_level_right_db: portable_atomic::AtomicF32::new(-90.0),
            output_level_left_db: portable_atomic::AtomicF32::new(-90.0),
            output_level_right_db: portable_atomic::AtomicF32::new(-90.0),
            spectrum_db: crate::common::spectrum::SharedSpectrum::default(),
        }
    }
}

impl std::ops::Deref for SharedState {
    type Target = ParamSharedState<ParamId>;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl std::ops::DerefMut for SharedState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

impl SharedBase for SharedState {
    fn set_host(&self, host: *const clap_host) {
        self.core.set_host(host);
    }

    fn clear_host(&self) {
        self.core.clear_host();
    }

    fn set_sample_rate(&self, sample_rate: f64) {
        self.core.set_sample_rate(sample_rate);
    }

    fn notify_gui_closed(&self) {
        self.core.request_gui_closed();
    }
}

impl ParamHost for SharedState {
    type Param = ParamId;

    fn params(&self) -> &crate::common::param_store::ParamStore<ParamId> {
        &self.core.params
    }
}

impl SharedStateExt<ParamId> for SharedState {
    fn params_get(&self, id: ParamId) -> f64 {
        self.core.params_get(id)
    }

    fn set_gesture_active(&self, id: ParamId, active: bool) {
        self.core.set_gesture_active(id, active);
    }

    fn is_gesture_active(&self, id: ParamId) -> bool {
        self.core.is_gesture_active(id)
    }

    fn set_param_from_host(&self, id: ParamId, value: f64) {
        self.core.set_param_from_host(id, value);
    }

    fn take_pending_param_notifications(&self) -> crate::common::ParamBits {
        self.core.take_pending_param_notifications()
    }

    fn requeue_pending_param_notifications(&self, bits: crate::common::ParamBits) {
        self.core.requeue_pending_param_notifications(bits);
    }

    fn take_pending_gesture_begin(&self) -> crate::common::ParamBits {
        self.core.take_pending_gesture_begin()
    }

    fn requeue_pending_gesture_begin(&self, bits: crate::common::ParamBits) {
        self.core.requeue_pending_gesture_begin(bits);
    }

    fn take_pending_gesture_end(&self) -> crate::common::ParamBits {
        self.core.take_pending_gesture_end()
    }

    fn requeue_pending_gesture_end(&self, bits: crate::common::ParamBits) {
        self.core.requeue_pending_gesture_end(bits);
    }
}

impl SharedState {
    pub fn bump_params_version(&self) {}

    pub fn input_levels_db(&self) -> [f32; 2] {
        [
            self.input_level_left_db.load(Ordering::Relaxed),
            self.input_level_right_db.load(Ordering::Relaxed),
        ]
    }

    pub fn output_levels_db(&self) -> [f32; 2] {
        [
            self.output_level_left_db.load(Ordering::Relaxed),
            self.output_level_right_db.load(Ordering::Relaxed),
        ]
    }

    pub fn spectrum_db(&self) -> [[f32; DEFAULT_SPECTRUM_BINS]; 2] {
        self.spectrum_db.get()
    }

    fn set_levels(&self, input: [f32; 2], output: [f32; 2]) {
        self.input_level_left_db.store(input[0], Ordering::Relaxed);
        self.input_level_right_db.store(input[1], Ordering::Relaxed);
        self.output_level_left_db
            .store(output[0], Ordering::Relaxed);
        self.output_level_right_db
            .store(output[1], Ordering::Relaxed);
    }
}

crate::impl_param_presets!(SharedState, ParamId, "transient", "maolan-transient-preset");

impl ParamSpec for ParamId {
    fn param_defs() -> &'static [crate::common::clap_harness::ParamDef<Self>] {
        &PARAMS
    }

    fn param_text(id: Self, value: f64) -> String {
        param_text(id, value)
    }

    fn parse_param_text(id: Self, text: &str) -> Option<f64> {
        parse_param_text(id, text)
    }
}

fn runtime_params(shared: &SharedState) -> TransientParams {
    TransientParams {
        band_count: shared.params.get(ParamId::BandCount).round() as usize,
        split_hz: std::array::from_fn(|split| shared.params.get(ParamId::split(split)) as f32),
        bands: std::array::from_fn(|band| BandParams {
            on: shared.params.get_bool(ParamId::band_on(band)),
            range_db: shared.params.get(ParamId::band_range(band)) as f32,
            sensitivity: shared.params.get(ParamId::band_sensitivity(band)) as f32,
        }),
        master_range_db: shared.params.get(ParamId::MasterRange) as f32,
        master_sensitivity: shared.params.get(ParamId::MasterSensitivity) as f32,
        duration_ms: shared.params.get(ParamId::Duration) as f32,
        release_ms: shared.params.get(ParamId::Release) as f32,
        output_gain_db: shared.params.get(ParamId::OutputGain) as f32,
    }
}

struct AudioProcessor {
    dsp: MultibandTransient,
    temp_left: Vec<f32>,
    temp_right: Vec<f32>,
    spectrum: StereoSpectrumAnalyzer<DEFAULT_SPECTRUM_BINS>,
    spectrum_samples_since_update: usize,
}

impl AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32) -> Self {
        Self {
            dsp: MultibandTransient::new(sample_rate as f32),
            temp_left: vec![0.0; max_frames as usize],
            temp_right: vec![0.0; max_frames as usize],
            spectrum: StereoSpectrumAnalyzer::new(),
            spectrum_samples_since_update: 0,
        }
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        apply_param_events(shared, &process.in_events(), sanitize_param_value);
        {
            let mut out_events = process.out_events();
            emit_pending_param_events_to_host(shared, &mut out_events);
        }

        let frames = process.frames_count() as usize;
        if self.temp_left.len() < frames {
            self.temp_left.resize(frames, 0.0);
            self.temp_right.resize(frames, 0.0);
        }
        let params = runtime_params(shared);
        let inputs_count = process.audio_inputs_count();
        let outputs_count = process.audio_outputs_count();

        let mut spectrum_ready = false;
        if inputs_count >= 2 && outputs_count >= 2 {
            shared.channels.store(2, Ordering::Release);
            let input_l = process.audio_inputs(0);
            let input_r = process.audio_inputs(1);
            self.temp_left[..frames].copy_from_slice(input_l.data32(0));
            self.temp_right[..frames].copy_from_slice(input_r.data32(0));
            let input_levels = [
                peak_db(&self.temp_left[..frames]),
                peak_db(&self.temp_right[..frames]),
            ];
            self.dsp.process_stereo(
                &mut self.temp_left[..frames],
                &mut self.temp_right[..frames],
                &params,
            );
            shared.set_levels(
                input_levels,
                [
                    peak_db(&self.temp_left[..frames]),
                    peak_db(&self.temp_right[..frames]),
                ],
            );

            let mut output_l = process.audio_outputs(0);
            output_l.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
            let mut output_r = process.audio_outputs(1);
            output_r.data32(0)[..frames].copy_from_slice(&self.temp_right[..frames]);
            self.spectrum
                .push_stereo(&self.temp_left[..frames], &self.temp_right[..frames]);
            spectrum_ready = true;
        } else if inputs_count >= 1 && outputs_count >= 1 {
            shared.channels.store(1, Ordering::Release);
            let input = process.audio_inputs(0);
            self.temp_left[..frames].copy_from_slice(input.data32(0));
            let input_level = peak_db(&self.temp_left[..frames]);
            self.dsp
                .process_mono(&mut self.temp_left[..frames], &params);
            shared.set_levels(
                [input_level, -90.0],
                [peak_db(&self.temp_left[..frames]), -90.0],
            );
            let mut output = process.audio_outputs(0);
            output.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
            self.spectrum.push_mono(&self.temp_left[..frames]);
            spectrum_ready = true;
        }

        self.spectrum_samples_since_update =
            self.spectrum_samples_since_update.saturating_add(frames);
        let update_interval = (shared.sample_rate() as f32 / 10.0).round().max(1.0) as usize;
        if spectrum_ready && self.spectrum_samples_since_update >= update_interval {
            self.spectrum_samples_since_update = 0;
            let spectrum = self.spectrum.compute(shared.sample_rate() as f32);
            shared.spectrum_db.set(&spectrum[0], &spectrum[1]);
        }

        CLAP_PROCESS_CONTINUE
    }
}

impl Processor<SharedState> for AudioProcessor {
    fn new(
        sample_rate: f64,
        max_frames: u32,
        _bus_data: Option<crate::common::bus::PluginSharedData>,
    ) -> Self {
        AudioProcessor::new(sample_rate, max_frames)
    }

    fn reset(&mut self) {
        self.dsp.reset();
        self.spectrum.reset();
        self.spectrum_samples_since_update = 0;
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        AudioProcessor::process(self, shared, process)
    }
}

fn peak_db(samples: &[f32]) -> f32 {
    let peak = crate::simd::peak_abs(samples);
    if peak > 0.0 {
        (20.0 * peak.log10()).clamp(-90.0, 20.0)
    } else {
        -90.0
    }
}

fn param_text(id: ParamId, value: f64) -> String {
    for split in 0..crate::transient::dsp::MAX_BANDS - 1 {
        if id == ParamId::split(split) {
            return format!("{value:.0} Hz");
        }
    }
    for band in 0..crate::transient::dsp::MAX_BANDS {
        if id == ParamId::band_on(band) {
            return if value >= 0.5 { "On" } else { "Off" }.to_string();
        }
        if id == ParamId::band_range(band) {
            return format!("{value:.1} dB");
        }
        if id == ParamId::band_sensitivity(band) {
            return format!("{value:.1}");
        }
    }
    match id {
        ParamId::BandCount => format!("{value:.0}"),
        ParamId::MasterRange | ParamId::OutputGain => format!("{value:.1} dB"),
        ParamId::MasterSensitivity => format!("{value:.1}"),
        ParamId::Duration | ParamId::Release => format!("{value:.2} ms"),
        _ => format!("{value:.2}"),
    }
}

fn parse_param_text(id: ParamId, text: &str) -> Option<f64> {
    let text = text.trim();
    for split in 0..crate::transient::dsp::MAX_BANDS - 1 {
        if id == ParamId::split(split) {
            return text.trim_end_matches("Hz").trim().parse().ok();
        }
    }
    for band in 0..crate::transient::dsp::MAX_BANDS {
        if id == ParamId::band_on(band) {
            return match text.to_ascii_lowercase().as_str() {
                "on" | "1" => Some(1.0),
                "off" | "0" => Some(0.0),
                _ => text.parse().ok(),
            };
        }
        if id == ParamId::band_range(band) {
            return text
                .trim_end_matches("db")
                .trim_end_matches("dB")
                .trim()
                .parse()
                .ok();
        }
        if id == ParamId::band_sensitivity(band) {
            return text.parse().ok();
        }
    }
    match id {
        ParamId::BandCount | ParamId::MasterSensitivity => text.parse().ok(),
        ParamId::MasterRange | ParamId::OutputGain => text
            .trim_end_matches("db")
            .trim_end_matches("dB")
            .trim()
            .parse()
            .ok(),
        ParamId::Duration | ParamId::Release => text.trim_end_matches("ms").trim().parse().ok(),
        _ => text.parse().ok(),
    }
}

impl StateHooks<SharedState> for PluginState {
    fn save(shared: &SharedState) -> Option<Vec<u8>> {
        PluginState::from_runtime(&shared.params)
            .to_bytes(STATE_HEADER_PREFIX)
            .ok()
    }

    fn load(shared: &SharedState, bytes: &[u8]) -> bool {
        let Ok(state) = PluginState::from_bytes(bytes, STATE_HEADER_PREFIX) else {
            return false;
        };
        state.apply(&shared.params);
        true
    }
}

clap_audio_ports_ext!(SharedState, AudioProcessor, GuiBridge);
clap_params_ext!(SharedState, AudioProcessor, GuiBridge);
clap_state_ext!(SharedState, AudioProcessor, GuiBridge, PluginState);
clap_tail_ext!(SharedState, AudioProcessor, GuiBridge, 0);
clap_gui_ext!(SharedState, AudioProcessor, GuiBridge);

unsafe extern "C-unwind" fn plugin_get_extension(
    plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    if plugin.is_null() || id.is_null() {
        return std::ptr::null();
    }
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        &raw const AUDIO_PORTS_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &raw const PARAMS_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_STATE {
        &raw const STATE_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_TAIL {
        &raw const TAIL_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI {
        &raw const GUI_EXT as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

const PORTS: PortConfig = PortConfig {
    inputs: mono_pair!("in_l", "in_r"),
    outputs: mono_pair!("out_l", "out_r"),
};

clap_create_fn!(SharedState, AudioProcessor, GuiBridge, PORTS);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_text_roundtrips() {
        for id in ParamId::all() {
            let value = PARAMS[id.as_index()].default;
            let text = param_text(id, value);
            let parsed = parse_param_text(id, &text).expect("parameter text should parse");
            assert!((parsed - value).abs() < 0.011, "{id:?}: {text}");
        }
    }

    #[test]
    fn band_helpers_cover_all_bands() {
        for band in 0..crate::transient::dsp::MAX_BANDS {
            let base = if band < 4 {
                9 + band * 3
            } else {
                49 + (band - 4) * 3
            };
            assert_eq!(ParamId::band_on(band).as_index(), base);
            assert_eq!(ParamId::band_range(band).as_index(), base + 1);
            assert_eq!(ParamId::band_sensitivity(band).as_index(), base + 2);
        }
    }

    #[test]
    fn state_roundtrip_preserves_dynamic_bands() {
        let shared = SharedState::default();
        shared.params.set(ParamId::BandCount, 32.0);
        shared.params.set(ParamId::Split2, 1800.0);
        shared.params.set(ParamId::Band3Range, -8.0);
        shared.params.set(ParamId::Band32On, 0.0);
        shared.params.set(ParamId::MasterSensitivity, 3.0);
        let bytes = PluginState::from_runtime(&shared.params)
            .to_bytes(STATE_HEADER_PREFIX)
            .expect("state should save");
        let restored = SharedState::default();
        PluginState::from_bytes(&bytes, STATE_HEADER_PREFIX)
            .expect("state should load")
            .apply(&restored.params);
        assert_eq!(restored.params.get(ParamId::BandCount), 32.0);
        assert_eq!(restored.params.get(ParamId::Split2), 1800.0);
        assert_eq!(restored.params.get(ParamId::Band3Range), -8.0);
        assert!(!restored.params.get_bool(ParamId::Band32On));
        assert_eq!(restored.params.get(ParamId::MasterSensitivity), 3.0);
    }
}
