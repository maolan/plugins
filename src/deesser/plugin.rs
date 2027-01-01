use std::{
    ffi::{CStr, c_char, c_void},
    sync::atomic::Ordering,
};

use maolan_clap::ffi::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_EXT_GUI, CLAP_EXT_PARAMS, CLAP_EXT_STATE,
    CLAP_EXT_TAIL, CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT, CLAP_INVALID_ID,
    CLAP_PLUGIN_FEATURE_AUDIO_EFFECT, CLAP_PLUGIN_FEATURE_MONO, CLAP_PLUGIN_FEATURE_STEREO,
    CLAP_PORT_MONO, CLAP_PROCESS_CONTINUE, CLAP_VERSION, clap_audio_port_info, clap_host,
    clap_plugin, clap_plugin_descriptor, clap_process_status,
};
use maolan_clap::process::Process;

use crate::common::clap_harness::{
    DescriptorMeta, ParamHost, ParamSharedState, ParamSpec, PortConfig, Processor, SharedBase,
    StateHooks,
};
use crate::common::{
    apply_param_events, bus, emit_pending_param_events_to_host, fft,
    peak_history::{PeakHistory, SharedPeakHistory},
    remote,
};
use crate::deesser::{
    dsp::{DeEsser, DeEsserParams},
    gui::GuiBridge,
    params::{PARAMS, ParamId, sanitize_param_value},
    state::PluginState,
};
use crate::{
    clap_create_fn, clap_descriptor, clap_gui_ext, clap_params_ext, clap_state_ext, clap_tail_ext,
    clap_track_info_ext, mono_pair,
};

const PLUGIN_ID: &[u8] = b"rs.maolan.deesser\0";
const PLUGIN_NAME: &[u8] = b"Maolan DeEsser\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VENDOR: &[u8] = b"Maolan\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Sibilance reduction processor\0";
const FEATURE_AUDIO_EFFECT: *const c_char = CLAP_PLUGIN_FEATURE_AUDIO_EFFECT.as_ptr();
const FEATURE_MONO: *const c_char = CLAP_PLUGIN_FEATURE_MONO.as_ptr();
const FEATURE_STEREO: *const c_char = CLAP_PLUGIN_FEATURE_STEREO.as_ptr();
const FEATURE_PTRS: &[*const c_char] = &[
    FEATURE_AUDIO_EFFECT,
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
    own_slot: std::sync::atomic::AtomicU32,
    history: SharedPeakHistory,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            core: ParamSharedState::default(),
            own_slot: std::sync::atomic::AtomicU32::new(u32::MAX),
            history: SharedPeakHistory::default(),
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

    fn on_instance_created(&self, bus_data: Option<bus::PluginSharedData>) {
        if let Some(data) = bus_data {
            self.set_own_slot(data.slot_index());
        }
    }
}

impl ParamHost for SharedState {
    type Param = ParamId;

    fn params(&self) -> &crate::common::param_store::ParamStore<ParamId> {
        &self.core.params
    }
}

crate::delegate_param_shared_ext!(SharedState, ParamId);

impl SharedState {
    pub fn bump_params_version(&self) {}

    pub fn set_own_slot(&self, slot: u32) {
        self.own_slot.store(slot, Ordering::Release);
    }

    pub fn own_slot(&self) -> u32 {
        self.own_slot.load(Ordering::Acquire)
    }

    pub fn display_timing(&self) -> (f32, f32) {
        self.history.display_timing(self.core.sample_rate())
    }

    pub fn input_levels_db(&self) -> [f32; 2] {
        self.history.input_levels_db()
    }

    pub fn output_levels_db(&self) -> [f32; 2] {
        self.history.output_levels_db()
    }
}

impl PeakHistory for SharedState {
    fn input_peak_sample(&self, channel: usize, index: usize) -> f32 {
        self.history.input_peak_sample(channel, index)
    }

    fn output_peak_sample(&self, channel: usize, index: usize) -> f32 {
        self.history.output_peak_sample(channel, index)
    }

    fn reduction_sample(&self, channel: usize, index: usize) -> f32 {
        self.history.reduction_sample(channel, index)
    }
}

crate::impl_param_presets!(SharedState, ParamId, "deesser", "maolan-deesser-preset");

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

    fn on_param_set(id: Self, shared: &ParamSharedState<Self>) {
        if id == ParamId::Channels {
            shared.request_audio_ports_rescan();
        }
    }
}

fn param_text(id: ParamId, value: f64) -> String {
    match id {
        ParamId::Channels => match value.round() as u32 {
            1 => "Mono".to_string(),
            2 => "Stereo".to_string(),
            _ => format!("{value:.0}"),
        },
        ParamId::InputGain | ParamId::OutputGain => format!("{value:.1} dB"),
        _ => format!("{value:.2}"),
    }
}

fn parse_param_text(id: ParamId, text: &str) -> Option<f64> {
    match id {
        ParamId::Channels => match text.trim().to_ascii_lowercase().as_str() {
            "mono" | "1" => Some(1.0),
            "stereo" | "2" => Some(2.0),
            _ => text.parse().ok(),
        },
        ParamId::InputGain | ParamId::OutputGain => {
            text.trim().trim_end_matches("dB").trim_end().parse().ok()
        }
        _ => text.parse().ok(),
    }
}

struct AudioProcessor {
    dsp: DeEsser,
    temp_left: Vec<f32>,
    temp_right: Vec<f32>,
    input_left: Vec<f32>,
    input_right: Vec<f32>,
    peak_counter: usize,
    input_peak_left: f32,
    input_peak_right: f32,
    output_peak_left: f32,
    output_peak_right: f32,
    bus_data: Option<bus::PluginSharedData>,
    fft_scratch: Vec<f32>,
    fft_mag: Vec<f32>,
    fft_analyzer: fft::SpectrumAnalyzer,
    published_parameters: bus::PluginParameters,
    last_remote_params_revision: u64,
}

impl AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32, bus_data: Option<bus::PluginSharedData>) -> Self {
        Self {
            dsp: DeEsser::new(sample_rate),
            temp_left: vec![0.0; max_frames as usize],
            temp_right: vec![0.0; max_frames as usize],
            input_left: vec![0.0; max_frames as usize],
            input_right: vec![0.0; max_frames as usize],
            peak_counter: 0,
            input_peak_left: 0.0,
            input_peak_right: 0.0,
            output_peak_left: 0.0,
            output_peak_right: 0.0,
            bus_data,
            fft_scratch: vec![0.0; max_frames as usize],
            fft_mag: vec![0.0; 1024],
            fft_analyzer: fft::SpectrumAnalyzer::new(max_frames as usize),
            published_parameters: bus::PluginParameters::default(),
            last_remote_params_revision: 0,
        }
    }

    fn reset(&mut self) {
        self.dsp.reset();
        self.peak_counter = 0;
        self.input_peak_left = 0.0;
        self.input_peak_right = 0.0;
        self.output_peak_left = 0.0;
        self.output_peak_right = 0.0;
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        if let Some(commands) =
            remote::take_remote_commands(shared.own_slot(), &mut self.last_remote_params_revision)
        {
            remote::apply_command_values(commands, |id, value| {
                crate::common::SharedStateExt::set_param_from_host(shared, id, value);
            });
        }
        apply_param_events(shared, &process.in_events(), sanitize_param_value);
        {
            let mut out_events = process.out_events();
            emit_pending_param_events_to_host(shared, &mut out_events);
        }
        remote::publish_parameters(
            &shared.core,
            shared.own_slot(),
            &mut self.published_parameters,
        );

        let frames = process.frames_count() as usize;
        if self.temp_left.len() < frames {
            self.temp_left.resize(frames, 0.0);
            self.temp_right.resize(frames, 0.0);
            self.input_left.resize(frames, 0.0);
            self.input_right.resize(frames, 0.0);
        }

        let inputs_count = process.audio_inputs_count();
        let outputs_count = process.audio_outputs_count();
        let input_gain = db_to_amp(shared.params.get(ParamId::InputGain) as f32);
        let output_gain = db_to_amp(shared.params.get(ParamId::OutputGain) as f32);
        let mut reduction_left_db = 0.0;
        let mut reduction_right_db = 0.0;

        if inputs_count >= 2 && outputs_count >= 2 {
            let input_l = process.audio_inputs(0);
            let input_r = process.audio_inputs(1);
            self.temp_left[..frames].copy_from_slice(input_l.data32(0));
            self.temp_right[..frames].copy_from_slice(input_r.data32(0));
            self.input_left[..frames].copy_from_slice(&self.temp_left[..frames]);
            self.input_right[..frames].copy_from_slice(&self.temp_right[..frames]);
            shared.history.set_input_levels_db(
                peak_db(&self.input_left[..frames]),
                peak_db(&self.input_right[..frames]),
            );
            for sample in &mut self.temp_left[..frames] {
                *sample *= input_gain;
            }
            for sample in &mut self.temp_right[..frames] {
                *sample *= input_gain;
            }

            self.dsp.process_stereo(
                &mut self.temp_left[..frames],
                &mut self.temp_right[..frames],
                &DeEsserParams {
                    intensity: shared.params.get(ParamId::Intensity),
                    sharpness: shared.params.get(ParamId::Sharpness),
                    depth: shared.params.get(ParamId::Depth),
                    filter: shared.params.get(ParamId::Filter),
                    monitor: shared.params.get_bool(ParamId::Monitor),
                },
            );
            reduction_left_db =
                gain_reduction_db(&self.input_left[..frames], &self.temp_left[..frames]);
            reduction_right_db =
                gain_reduction_db(&self.input_right[..frames], &self.temp_right[..frames]);
            for sample in &mut self.temp_left[..frames] {
                *sample *= output_gain;
            }
            for sample in &mut self.temp_right[..frames] {
                *sample *= output_gain;
            }

            {
                let mut output_l = process.audio_outputs(0);
                output_l.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
            }
            {
                let mut output_r = process.audio_outputs(1);
                output_r.data32(0)[..frames].copy_from_slice(&self.temp_right[..frames]);
            }
        } else if inputs_count >= 1 && outputs_count >= 1 {
            let input_port = process.audio_inputs(0);
            self.temp_left[..frames].copy_from_slice(input_port.data32(0));
            self.temp_right[..frames].fill(0.0);
            self.input_left[..frames].copy_from_slice(&self.temp_left[..frames]);
            self.input_right[..frames].fill(0.0);
            shared
                .history
                .set_input_levels_db(peak_db(&self.input_left[..frames]), -90.0);
            for sample in &mut self.temp_left[..frames] {
                *sample *= input_gain;
            }

            self.dsp.process_stereo(
                &mut self.temp_left[..frames],
                &mut self.temp_right[..frames],
                &DeEsserParams {
                    intensity: shared.params.get(ParamId::Intensity),
                    sharpness: shared.params.get(ParamId::Sharpness),
                    depth: shared.params.get(ParamId::Depth),
                    filter: shared.params.get(ParamId::Filter),
                    monitor: shared.params.get_bool(ParamId::Monitor),
                },
            );
            reduction_left_db =
                gain_reduction_db(&self.input_left[..frames], &self.temp_left[..frames]);
            for sample in &mut self.temp_left[..frames] {
                *sample *= output_gain;
            }

            let mut output_port = process.audio_outputs(0);
            output_port.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
        }

        if shared.params.get_bool(ParamId::Monitor) {
            reduction_left_db = 0.0;
            reduction_right_db = 0.0;
        }
        shared.history.set_output_levels_db(
            peak_db(&self.temp_left[..frames]),
            peak_db(&self.temp_right[..frames]),
        );
        for i in 0..frames {
            self.input_peak_left = self.input_peak_left.max(self.input_left[i].abs());
            self.input_peak_right = self.input_peak_right.max(self.input_right[i].abs());
            self.output_peak_left = self.output_peak_left.max(self.temp_left[i].abs());
            self.output_peak_right = self.output_peak_right.max(self.temp_right[i].abs());
            if self.peak_counter + 1 >= crate::common::peak_history::WAVEFORM_DECIMATION {
                shared.history.push_display_sample(
                    self.input_peak_left,
                    self.input_peak_right,
                    self.output_peak_left,
                    self.output_peak_right,
                    reduction_left_db,
                    reduction_right_db,
                );
                self.input_peak_left = 0.0;
                self.input_peak_right = 0.0;
                self.output_peak_left = 0.0;
                self.output_peak_right = 0.0;
                self.peak_counter = 0;
            } else {
                self.peak_counter += 1;
            }
        }
        shared.history.update_write_position(self.peak_counter);
        if bus::needs(bus::NEED_HISTORY)
            && let Some(bus) = &self.bus_data
            && let Some(slot) = bus.history_slot()
        {
            let snapshot = shared.history.snapshot();
            slot.write(|history| *history = snapshot);
        }

        if let Some(ref bus) = self.bus_data
            && bus::needs(bus::NEED_FFT)
        {
            self.fft_scratch[..frames].fill(0.0);
            for i in 0..frames {
                self.fft_scratch[i] = (self.temp_left[i] + self.temp_right[i]) * 0.5;
            }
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

impl Processor<SharedState> for AudioProcessor {
    fn new(
        sample_rate: f64,
        max_frames: u32,
        bus_data: Option<crate::common::bus::PluginSharedData>,
    ) -> Self {
        AudioProcessor::new(sample_rate, max_frames, bus_data)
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
            .to_bytes(crate::deesser::state::STATE_HEADER_PREFIX)
            .ok()
    }

    fn load(shared: &SharedState, bytes: &[u8]) -> bool {
        let Ok(state) = PluginState::from_bytes(bytes, crate::deesser::state::STATE_HEADER_PREFIX)
        else {
            return false;
        };
        state.apply(&shared.params);
        shared.request_audio_ports_rescan();
        true
    }
}

fn channel_count_from_value(value: f64) -> u32 {
    (value.round() as u32).clamp(1, 2)
}

fn db_to_amp(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

fn peak_db(samples: &[f32]) -> f32 {
    let peak = crate::simd::peak_abs(samples);
    if peak > 0.0 {
        20.0 * peak.log10()
    } else {
        -90.0
    }
}

fn gain_reduction_db(input: &[f32], output: &[f32]) -> f32 {
    input
        .iter()
        .zip(output)
        .fold(0.0_f32, |reduction, (&input, &output)| {
            let input = input.abs();
            if input <= 1.0e-6 {
                return reduction;
            }
            let db = 20.0 * (input / output.abs().max(1.0e-6)).log10();
            reduction.max(db)
        })
        .clamp(0.0, 60.0)
}

unsafe extern "C-unwind" fn ext_audio_ports_count(
    plugin: *const clap_plugin,
    _is_input: bool,
) -> u32 {
    if plugin.is_null() {
        return 0;
    }
    let instance = unsafe {
        crate::common::clap_harness::instance::<SharedState, AudioProcessor, GuiBridge, ()>(plugin)
    };
    channel_count_from_value(instance.shared.params.get(ParamId::Channels))
}

unsafe extern "C-unwind" fn ext_audio_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if plugin.is_null() || info.is_null() {
        return false;
    }
    let instance = unsafe {
        crate::common::clap_harness::instance::<SharedState, AudioProcessor, GuiBridge, ()>(plugin)
    };
    let channels = channel_count_from_value(instance.shared.params.get(ParamId::Channels));
    if index >= channels {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = index;
    info.channel_count = 1;
    info.port_type = CLAP_PORT_MONO.as_ptr();
    info.in_place_pair = CLAP_INVALID_ID;
    info.flags = CLAP_AUDIO_PORT_IS_MAIN;
    let name = match (is_input, channels, index) {
        (true, 2, 0) => "in_l",
        (true, 2, 1) => "in_r",
        (true, 1, 0) => "in",
        (false, 2, 0) => "out_l",
        (false, 2, 1) => "out_r",
        (false, 1, 0) => "out",
        _ => "",
    };
    crate::common::copy_str_to_array(name, &mut info.name);
    true
}

static AUDIO_PORTS_EXT: maolan_clap::ffi::clap_plugin_audio_ports =
    maolan_clap::ffi::clap_plugin_audio_ports {
        count: Some(ext_audio_ports_count),
        get: Some(ext_audio_ports_get),
    };

clap_params_ext!(SharedState, AudioProcessor, GuiBridge);
clap_state_ext!(SharedState, AudioProcessor, GuiBridge, PluginState);
clap_tail_ext!(SharedState, AudioProcessor, GuiBridge, 0);
clap_gui_ext!(SharedState, AudioProcessor, GuiBridge);
clap_track_info_ext!(SharedState, AudioProcessor, GuiBridge);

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
    } else if id == CLAP_EXT_TRACK_INFO || id == CLAP_EXT_TRACK_INFO_COMPAT {
        &raw const TRACK_INFO_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI {
        &raw const GUI_EXT as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

const PORTS: PortConfig = PortConfig {
    inputs: mono_pair!("Left", "Right"),
    outputs: mono_pair!("Left", "Right"),
};

clap_create_fn!(
    SharedState,
    AudioProcessor,
    GuiBridge,
    PORTS,
    bus bus::PluginSharedData::new(bus::PluginType::Deesser)
        .with_fft(bus::FftData::default())
        .with_history()
);

#[cfg(test)]
mod tests {
    use super::{ParamId, channel_count_from_value, gain_reduction_db};

    #[test]
    fn parameter_text_roundtrips() {
        for id in ParamId::all() {
            let value = super::PARAMS[id.as_index()].default;
            let text = super::param_text(id, value);
            let parsed = super::parse_param_text(id, &text).expect("parameter text should parse");
            assert!(
                (parsed - value).abs() < 0.011,
                "{id:?}: {value} -> {text} -> {parsed}"
            );
        }
    }

    #[test]
    fn channel_parameter_selects_one_or_two_ports() {
        assert_eq!(channel_count_from_value(1.0), 1);
        assert_eq!(channel_count_from_value(2.0), 2);
    }

    #[test]
    fn reduction_history_measures_attenuation() {
        assert!((gain_reduction_db(&[1.0, 0.5], &[0.5, 0.25]) - 6.0206).abs() < 0.001);
        assert_eq!(gain_reduction_db(&[0.5], &[1.0]), 0.0);
    }
}
