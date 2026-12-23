use std::ffi::{CStr, c_char, c_void};

use maolan_clap::{
    ffi::{
        CLAP_EXT_AUDIO_PORTS, CLAP_EXT_GUI, CLAP_EXT_LATENCY, CLAP_EXT_PARAMS, CLAP_EXT_STATE,
        CLAP_EXT_TAIL, CLAP_PLUGIN_FEATURE_AUDIO_EFFECT, CLAP_PLUGIN_FEATURE_MONO,
        CLAP_PLUGIN_FEATURE_PITCH_CORRECTION, CLAP_PLUGIN_FEATURE_STEREO, CLAP_PROCESS_CONTINUE,
        CLAP_VERSION, clap_host, clap_plugin, clap_plugin_descriptor, clap_process_status,
    },
    process::Process,
};

use crate::common::clap_harness::{
    DescriptorMeta, ParamHost, ParamSharedState, ParamSpec, PortConfig, Processor, SharedBase,
    StateHooks,
};
use crate::common::{apply_param_events, emit_pending_param_events_to_host};
use crate::correct::{
    dsp::{Correct, CorrectParams, CorrectionResult, LATENCY_SAMPLES},
    gui::GuiBridge,
    params::{self, PARAMS, ParamId, sanitize_param_value, value_text},
    state::PluginState,
};
use crate::{
    clap_audio_ports_ext, clap_create_fn, clap_descriptor, clap_gui_ext, clap_latency_ext,
    clap_params_ext, clap_state_ext, clap_tail_ext, mono_pair,
};

const PLUGIN_ID: &[u8] = b"rs.maolan.correct\0";
const PLUGIN_NAME: &[u8] = b"Maolan Correct\0";
const PLUGIN_VENDOR: &[u8] = b"Maolan\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Real-time scale-aware pitch correction\0";
const FEATURE_AUDIO_EFFECT: *const c_char = CLAP_PLUGIN_FEATURE_AUDIO_EFFECT.as_ptr();
const FEATURE_PITCH_CORRECTION: *const c_char = CLAP_PLUGIN_FEATURE_PITCH_CORRECTION.as_ptr();
const FEATURE_MONO: *const c_char = CLAP_PLUGIN_FEATURE_MONO.as_ptr();
const FEATURE_STEREO: *const c_char = CLAP_PLUGIN_FEATURE_STEREO.as_ptr();
const FEATURE_PTRS: &[*const c_char] = &[
    FEATURE_AUDIO_EFFECT,
    FEATURE_PITCH_CORRECTION,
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
    pub detected: std::sync::atomic::AtomicBool,
    pub detected_note: portable_atomic::AtomicF64,
    pub target_note: portable_atomic::AtomicF64,
    pub cents: portable_atomic::AtomicF64,
    pub shift_semitones: portable_atomic::AtomicF64,
    pub clarity: portable_atomic::AtomicF64,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            core: ParamSharedState::default(),
            detected: std::sync::atomic::AtomicBool::new(false),
            detected_note: portable_atomic::AtomicF64::new(0.0),
            target_note: portable_atomic::AtomicF64::new(0.0),
            cents: portable_atomic::AtomicF64::new(0.0),
            shift_semitones: portable_atomic::AtomicF64::new(0.0),
            clarity: portable_atomic::AtomicF64::new(0.0),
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
}

impl ParamHost for SharedState {
    type Param = ParamId;

    fn params(&self) -> &crate::common::param_store::ParamStore<ParamId> {
        &self.core.params
    }
}

crate::delegate_param_shared_ext!(SharedState, ParamId);
crate::impl_param_presets!(SharedState, ParamId, "correct", "maolan-correct-preset");

impl ParamSpec for ParamId {
    fn param_defs() -> &'static [crate::common::clap_harness::ParamDef<Self>] {
        &PARAMS
    }

    fn param_text(id: Self, value: f64) -> String {
        value_text(id, value)
    }

    fn parse_param_text(id: Self, text: &str) -> Option<f64> {
        parse_param_text(id, text)
    }
}

impl SharedState {
    pub fn bump_params_version(&self) {}

    pub fn report_detection(&self, result: CorrectionResult) {
        use std::sync::atomic::Ordering;
        self.detected.store(result.detected, Ordering::Relaxed);
        self.detected_note
            .store(result.detected_note as f64, Ordering::Relaxed);
        self.target_note
            .store(result.target_note as f64, Ordering::Relaxed);
        self.cents.store(result.cents as f64, Ordering::Relaxed);
        self.shift_semitones
            .store(result.shift_semitones as f64, Ordering::Relaxed);
        self.clarity.store(result.clarity as f64, Ordering::Relaxed);
    }
}

struct AudioProcessor {
    dsp: Correct,
    temp_left: Vec<f32>,
    temp_right: Vec<f32>,
}

impl AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32) -> Self {
        Self {
            dsp: Correct::new(sample_rate),
            temp_left: vec![0.0; max_frames as usize],
            temp_right: vec![0.0; max_frames as usize],
        }
    }

    fn reset(&mut self) {
        self.dsp.reset();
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
        if process.audio_inputs_count() < 1 || process.audio_outputs_count() < 1 {
            return CLAP_PROCESS_CONTINUE;
        }

        let stereo = process.audio_inputs_count() >= 2 && process.audio_outputs_count() >= 2;
        let channels = if stereo { 2 } else { 1 };
        {
            let input = process.audio_inputs(0);
            self.temp_left[..frames].copy_from_slice(input.data32(0));
        }
        if stereo {
            let input = process.audio_inputs(1);
            self.temp_right[..frames].copy_from_slice(input.data32(0));
        } else {
            self.temp_right[..frames].fill(0.0);
        }

        let params = CorrectParams {
            scale: params::scale(shared.params.get(ParamId::Scale)),
            root: params::root(shared.params.get(ParamId::Root)).semitone(),
            strength: shared.params.get(ParamId::Strength) as f32 / 100.0,
            response_ms: shared.params.get(ParamId::Response) as f32,
            formant_correction: shared.params.get_bool(ParamId::FormantCorrection),
            reference_hz: shared.params.get(ParamId::ReferenceHz) as f32,
            clarity_threshold: shared.params.get(ParamId::ClarityThreshold) as f32,
        };
        self.dsp.process(
            &mut self.temp_left[..frames],
            &mut self.temp_right[..frames],
            channels,
            params,
        );
        shared.report_detection(self.dsp.result());
        if let Some(ref notifier) = *shared.poll_notifier.lock() {
            notifier.notify();
        }

        {
            let mut output = process.audio_outputs(0);
            output.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
        }
        if stereo {
            let mut output = process.audio_outputs(1);
            output.data32(0)[..frames].copy_from_slice(&self.temp_right[..frames]);
        }
        CLAP_PROCESS_CONTINUE
    }
}

fn parse_param_text(id: ParamId, text: &str) -> Option<f64> {
    match id {
        ParamId::Scale => maolan_widgets::app::options::PianoScale::from_label(text)
            .and_then(|scale| {
                maolan_widgets::app::options::PianoScale::ALL
                    .iter()
                    .position(|candidate| *candidate == scale)
            })
            .map(|index| index as f64),
        ParamId::Root => maolan_widgets::app::options::PianoScaleRoot::from_label(text)
            .map(|root| root.semitone() as f64),
        ParamId::FormantCorrection => match text.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" => Some(1.0),
            "off" | "false" | "0" => Some(0.0),
            _ => None,
        },
        ParamId::Response => text.trim().trim_end_matches("ms").trim().parse().ok(),
        ParamId::Strength => text.trim().trim_end_matches('%').trim().parse().ok(),
        ParamId::ReferenceHz => text.trim().trim_end_matches("Hz").trim().parse().ok(),
        ParamId::ClarityThreshold => text.trim().parse().ok(),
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
        AudioProcessor::reset(self)
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        AudioProcessor::process(self, shared, process)
    }
}

impl StateHooks<SharedState> for PluginState {
    fn save(shared: &SharedState) -> Option<Vec<u8>> {
        PluginState::from_runtime(&shared.params)
            .to_bytes(crate::correct::state::STATE_HEADER_PREFIX)
            .ok()
    }

    fn load(shared: &SharedState, bytes: &[u8]) -> bool {
        let Ok(state) = PluginState::from_bytes(bytes, crate::correct::state::STATE_HEADER_PREFIX)
        else {
            return false;
        };
        state.apply(&shared.params);
        true
    }
}

clap_audio_ports_ext!(SharedState, AudioProcessor, GuiBridge);
clap_params_ext!(SharedState, AudioProcessor, GuiBridge);
clap_state_ext!(SharedState, AudioProcessor, GuiBridge, PluginState);
clap_latency_ext!(SharedState, AudioProcessor, GuiBridge, LATENCY_SAMPLES);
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
    } else if id == CLAP_EXT_LATENCY {
        &raw const LATENCY_EXT as *const _ as *const c_void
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

clap_create_fn!(SharedState, AudioProcessor, GuiBridge, PORTS,);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrips_scale_and_formant_correction() {
        let shared = SharedState::default();
        shared.params.set(ParamId::Scale, 0.0);
        shared.params.set(ParamId::Root, 6.0);
        shared.params.set(ParamId::FormantCorrection, 0.0);
        let bytes = PluginState::save(&shared).unwrap();
        let restored = SharedState::default();
        assert!(PluginState::load(&restored, &bytes));
        assert_eq!(restored.params.get(ParamId::Scale), 0.0);
        assert_eq!(restored.params.get(ParamId::Root), 6.0);
        assert_eq!(restored.params.get(ParamId::FormantCorrection), 0.0);
    }
}
