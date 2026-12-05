use std::{
    ffi::{CStr, c_char, c_void},
    sync::atomic::{AtomicU32, Ordering},
};

use maolan_clap::{
    ffi::{
        CLAP_EXT_AUDIO_PORTS, CLAP_EXT_GUI, CLAP_EXT_LATENCY, CLAP_EXT_PARAMS, CLAP_EXT_STATE,
        CLAP_EXT_TAIL, CLAP_PLUGIN_FEATURE_AUDIO_EFFECT, CLAP_PLUGIN_FEATURE_DELAY,
        CLAP_PLUGIN_FEATURE_MONO, CLAP_PLUGIN_FEATURE_STEREO, CLAP_PROCESS_CONTINUE, CLAP_VERSION,
        clap_host, clap_plugin, clap_plugin_descriptor, clap_process_status,
    },
    process::Process,
};

use crate::common::clap_harness::{
    DescriptorMeta, ParamHost, ParamSharedState, ParamSpec, PortConfig, Processor, SharedBase,
    StateHooks,
};
use crate::common::{apply_param_events, emit_pending_param_events_to_host};
use crate::lag::{
    dsp::Lag,
    gui::GuiBridge,
    params::{PARAMS, ParamId, sanitize_param_value},
    state::{PluginState, STATE_HEADER_PREFIX},
};
use crate::{
    clap_create_fn, clap_descriptor, clap_gui_ext, clap_params_ext, clap_state_ext, clap_tail_ext,
    mono_pair,
};

const PLUGIN_ID: &[u8] = b"rs.maolan.lag\0";
const PLUGIN_NAME: &[u8] = b"Maolan Lag\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VENDOR: &[u8] = b"Maolan\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Independent mono and stereo latency in samples\0";
const FEATURE_AUDIO_EFFECT: *const c_char = CLAP_PLUGIN_FEATURE_AUDIO_EFFECT.as_ptr();
const FEATURE_DELAY: *const c_char = CLAP_PLUGIN_FEATURE_DELAY.as_ptr();
const FEATURE_MONO: *const c_char = CLAP_PLUGIN_FEATURE_MONO.as_ptr();
const FEATURE_STEREO: *const c_char = CLAP_PLUGIN_FEATURE_STEREO.as_ptr();
const FEATURE_PTRS: &[*const c_char] = &[
    FEATURE_AUDIO_EFFECT,
    FEATURE_DELAY,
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
    channels: AtomicU32,
}

impl Default for SharedState {
    fn default() -> Self {
        let core = ParamSharedState::default();
        let channels = core.params.get(ParamId::Channels).round() as u32;
        Self {
            core,
            channels: AtomicU32::new(channels),
        }
    }
}

impl std::ops::Deref for SharedState {
    type Target = ParamSharedState<ParamId>;

    fn deref(&self) -> &Self::Target {
        &self.core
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

    fn on_param_set(&self, param_index: usize) {
        if param_index == ParamId::Channels.as_index() {
            self.sync_channels_from_params();
            self.core.request_audio_ports_rescan();
            self.core.request_latency_changed();
        } else if matches!(
            ParamId::from_raw(param_index as u32),
            Some(ParamId::Left | ParamId::Right | ParamId::Link)
        ) {
            self.core.request_latency_changed();
        }
    }
}

impl ParamHost for SharedState {
    type Param = ParamId;

    fn params(&self) -> &crate::common::param_store::ParamStore<ParamId> {
        &self.core.params
    }
}

impl crate::common::SharedStateExt<ParamId> for SharedState {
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
        self.handle_param_change(id);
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

crate::impl_param_presets!(SharedState, ParamId, "lag", "maolan-lag-preset");

impl SharedState {
    pub fn bump_params_version(&self) {}

    pub fn channels(&self) -> u32 {
        self.channels.load(Ordering::Acquire)
    }

    fn sync_channels_from_params(&self) {
        let channels = self.params.get(ParamId::Channels).round() as u32;
        self.channels.store(channels.clamp(1, 2), Ordering::Release);
    }

    pub fn set_param_outbound_only(&self, id: ParamId, value: f64) {
        self.core.set_param_outbound_only(id, value);
        self.handle_param_change(id);
    }

    fn handle_param_change(&self, id: ParamId) {
        if id == ParamId::Channels {
            self.sync_channels_from_params();
            self.core.request_audio_ports_rescan();
        }
        self.core.request_latency_changed();
    }

    pub fn delays_samples(&self) -> [usize; 2] {
        let left = self.params.get(ParamId::Left).round() as usize;
        let right = if self.channels() == 2 && !self.params.get_bool(ParamId::Link) {
            self.params.get(ParamId::Right).round() as usize
        } else {
            left
        };
        [left, right]
    }

    pub fn latency_samples(&self) -> u32 {
        self.delays_samples().into_iter().max().unwrap_or(0) as u32
    }
}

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

fn param_text(id: ParamId, value: f64) -> String {
    match id {
        ParamId::Left | ParamId::Right => format!("{value:.0} samples"),
        ParamId::Link => {
            if value >= 0.5 {
                "Linked".to_string()
            } else {
                "Unlinked".to_string()
            }
        }
        ParamId::Channels => {
            if value.round() as u32 >= 2 {
                "Stereo".to_string()
            } else {
                "Mono".to_string()
            }
        }
    }
}

fn parse_param_text(id: ParamId, text: &str) -> Option<f64> {
    let text = text.trim();
    match id {
        ParamId::Left | ParamId::Right => text
            .trim_end_matches("samples")
            .trim_end_matches("sample")
            .trim()
            .parse()
            .ok(),
        ParamId::Link => match text.to_ascii_lowercase().as_str() {
            "linked" | "on" | "1" => Some(1.0),
            "unlinked" | "off" | "0" => Some(0.0),
            _ => text.parse().ok(),
        },
        ParamId::Channels => match text.to_ascii_lowercase().as_str() {
            "mono" | "1" => Some(1.0),
            "stereo" | "2" => Some(2.0),
            _ => text.parse().ok(),
        },
    }
}

struct AudioProcessor {
    dsp: Lag,
    temp_left: Vec<f32>,
    temp_right: Vec<f32>,
}

impl AudioProcessor {
    fn new(max_frames: u32) -> Self {
        Self {
            dsp: Lag::default(),
            temp_left: vec![0.0; max_frames as usize],
            temp_right: vec![0.0; max_frames as usize],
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
        let delays = shared.delays_samples();
        let inputs_count = process.audio_inputs_count();
        let outputs_count = process.audio_outputs_count();

        if inputs_count >= 2 && outputs_count >= 2 {
            let input_l = process.audio_inputs(0);
            let input_r = process.audio_inputs(1);
            self.temp_left[..frames].copy_from_slice(input_l.data32(0));
            self.temp_right[..frames].copy_from_slice(input_r.data32(0));
            self.dsp.process_stereo(
                &mut self.temp_left[..frames],
                &mut self.temp_right[..frames],
                delays,
            );

            let mut output_l = process.audio_outputs(0);
            output_l.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
            let mut output_r = process.audio_outputs(1);
            output_r.data32(0)[..frames].copy_from_slice(&self.temp_right[..frames]);
        } else if inputs_count >= 1 && outputs_count >= 1 {
            let input = process.audio_inputs(0);
            self.temp_left[..frames].copy_from_slice(input.data32(0));
            self.dsp
                .process_mono(&mut self.temp_left[..frames], delays[0]);
            let mut output = process.audio_outputs(0);
            output.data32(0)[..frames].copy_from_slice(&self.temp_left[..frames]);
        }

        CLAP_PROCESS_CONTINUE
    }
}

impl Processor<SharedState> for AudioProcessor {
    fn new(
        _sample_rate: f64,
        max_frames: u32,
        _bus_data: Option<crate::common::bus::PluginSharedData>,
    ) -> Self {
        AudioProcessor::new(max_frames)
    }

    fn reset(&mut self) {
        self.dsp.reset();
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        AudioProcessor::process(self, shared, process)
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
        shared.sync_channels_from_params();
        shared.core.request_audio_ports_rescan();
        shared.core.request_latency_changed();
        true
    }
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
    instance.shared.channels()
}

unsafe extern "C-unwind" fn ext_audio_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut maolan_clap::ffi::clap_audio_port_info,
) -> bool {
    if plugin.is_null() || info.is_null() {
        return false;
    }
    let instance = unsafe {
        crate::common::clap_harness::instance::<SharedState, AudioProcessor, GuiBridge, ()>(plugin)
    };
    let channels = instance.shared.channels();
    if index >= channels {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = index;
    info.flags = maolan_clap::ffi::CLAP_AUDIO_PORT_IS_MAIN;
    info.channel_count = 1;
    info.port_type = maolan_clap::ffi::CLAP_PORT_MONO.as_ptr();
    info.in_place_pair = maolan_clap::ffi::CLAP_INVALID_ID;
    let name = match (is_input, channels, index) {
        (true, 2, 0) => "Left input",
        (true, 2, 1) => "Right input",
        (true, 1, 0) => "Input",
        (false, 2, 0) => "Left output",
        (false, 2, 1) => "Right output",
        (false, 1, 0) => "Output",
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

unsafe extern "C-unwind" fn ext_latency_get(plugin: *const clap_plugin) -> u32 {
    if plugin.is_null() {
        return 0;
    }
    let instance = unsafe {
        crate::common::clap_harness::instance::<SharedState, AudioProcessor, GuiBridge, ()>(plugin)
    };
    instance.shared.latency_samples()
}

static LATENCY_EXT: maolan_clap::ffi::clap_plugin_latency = maolan_clap::ffi::clap_plugin_latency {
    get: Some(ext_latency_get),
};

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
    inputs: mono_pair!("Left", "Right"),
    outputs: mono_pair!("Left", "Right"),
};

clap_create_fn!(SharedState, AudioProcessor, GuiBridge, PORTS);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::SharedStateExt;

    #[test]
    fn parameter_text_roundtrips() {
        for id in ParamId::all() {
            let value = PARAMS[id.as_index()].default;
            let text = param_text(id, value);
            assert_eq!(parse_param_text(id, &text), Some(value));
        }
    }

    #[test]
    fn channels_param_updates_audio_port_count() {
        let shared = SharedState::default();
        assert_eq!(shared.channels(), 2);
        shared.set_param_outbound_only(ParamId::Channels, 1.0);
        assert_eq!(shared.channels(), 1);
        shared.set_param_from_host(ParamId::Channels, 2.0);
        assert_eq!(shared.channels(), 2);
    }

    #[test]
    fn unlinked_stereo_latency_is_the_longer_channel_delay() {
        let shared = SharedState::default();
        shared.set_param_outbound_only(ParamId::Left, 12.0);
        shared.set_param_outbound_only(ParamId::Right, 30.0);
        assert_eq!(shared.delays_samples(), [12, 30]);
        assert_eq!(shared.latency_samples(), 30);
    }

    #[test]
    fn linked_stereo_uses_left_delay_for_both_channels() {
        let shared = SharedState::default();
        shared.set_param_outbound_only(ParamId::Left, 12.0);
        shared.set_param_outbound_only(ParamId::Right, 30.0);
        shared.set_param_outbound_only(ParamId::Link, 1.0);
        assert_eq!(shared.delays_samples(), [12, 12]);
        assert_eq!(shared.latency_samples(), 12);
    }

    #[test]
    fn mono_ignores_right_delay() {
        let shared = SharedState::default();
        shared.set_param_outbound_only(ParamId::Left, 12.0);
        shared.set_param_outbound_only(ParamId::Right, 30.0);
        shared.set_param_outbound_only(ParamId::Channels, 1.0);
        assert_eq!(shared.delays_samples(), [12, 12]);
        assert_eq!(shared.latency_samples(), 12);
    }

    #[test]
    fn state_roundtrip_preserves_parameters() {
        let shared = SharedState::default();
        shared.set_param_outbound_only(ParamId::Left, 24.0);
        shared.set_param_outbound_only(ParamId::Right, 48.0);
        shared.set_param_outbound_only(ParamId::Link, 1.0);
        shared.set_param_outbound_only(ParamId::Channels, 1.0);
        let bytes = PluginState::from_runtime(&shared.params)
            .to_bytes(STATE_HEADER_PREFIX)
            .expect("state should save");

        let restored = SharedState::default();
        PluginState::from_bytes(&bytes, STATE_HEADER_PREFIX)
            .expect("state should load")
            .apply(&restored.params);
        restored.sync_channels_from_params();
        assert_eq!(restored.params.get(ParamId::Left), 24.0);
        assert_eq!(restored.params.get(ParamId::Right), 48.0);
        assert!(restored.params.get_bool(ParamId::Link));
        assert_eq!(restored.channels(), 1);
    }
}
