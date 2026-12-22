use std::{
    ffi::{CStr, c_char, c_void},
    path::{Path, PathBuf},
    ptr::{NonNull, null, null_mut},
    sync::{Arc, atomic::Ordering},
};

use maolan_clap::{
    events::InputEvents,
    ffi::{
        CLAP_AUDIO_PORT_IS_MAIN, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_NOTE_CHOKE,
        CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_VALUE, CLAP_EXT_NOTE_NAME,
        CLAP_EXT_RESOURCE_DIRECTORY, CLAP_NOTE_DIALECT_MIDI, CLAP_PARAM_REQUIRES_PROCESS,
        CLAP_PLUGIN_FEATURE_INSTRUMENT, CLAP_PLUGIN_FEATURE_MONO, CLAP_PROCESS_CONTINUE,
        CLAP_VERSION, clap_audio_port_info, clap_gui_resize_hints, clap_host, clap_id,
        clap_input_events, clap_istream, clap_note_name, clap_note_port_info, clap_ostream,
        clap_output_events, clap_param_info, clap_plugin, clap_plugin_audio_ports,
        clap_plugin_descriptor, clap_plugin_gui, clap_plugin_latency, clap_plugin_note_name,
        clap_plugin_note_ports, clap_plugin_params, clap_plugin_resource_directory,
        clap_plugin_state, clap_plugin_tail, clap_process, clap_process_status, clap_window,
    },
    process::Process,
    stream::{IStream, OStream},
};

use crate::common::clap_harness::{Processor, SharedBase};
use crate::common::{bus, fft, resource_directory};
use crate::drums::{
    download,
    engine::{
        DrumGizmoEngine, EventType, MAX_CHANNELS, OUTPUT_PORT_COUNT, STEREO_OUTPUT_PORT_COUNT,
        VoiceEvent, limiter::Limiter, output_channel_range,
    },
    gui::GuiBridge,
    params::{PARAMS, ParamId, sanitize_param_value},
    shared::SharedState,
    state::PluginState,
};

const PLUGIN_ID: &[u8] = b"rs.maolan.drums\0";
const PLUGIN_NAME: &[u8] = b"Maolan Drums\0";
const PLUGIN_VENDOR: &[u8] = b"maolan\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Drum sampler CLAP plugin\0";

const FEATURE_INSTRUMENT: *const c_char = CLAP_PLUGIN_FEATURE_INSTRUMENT.as_ptr();
const FEATURE_MONO: *const c_char = CLAP_PLUGIN_FEATURE_MONO.as_ptr();

struct SyncFeatureList([*const c_char; 3]);
unsafe impl Sync for SyncFeatureList {}

struct SyncDescriptor(clap_plugin_descriptor);
unsafe impl Sync for SyncDescriptor {}

static FEATURES: SyncFeatureList = SyncFeatureList([FEATURE_INSTRUMENT, FEATURE_MONO, null()]);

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

struct AudioProcessor {
    shared: Arc<SharedState>,
    engine: Arc<DrumGizmoEngine>,
    limiter: Limiter,
    last_params_version: u64,
    bus_data: Option<bus::PluginSharedData>,
    fft_scratch: Vec<f32>,
    fft_mag: Vec<f32>,
    fft_analyzer: fft::SpectrumAnalyzer,
}

impl AudioProcessor {
    fn new(
        shared: Arc<SharedState>,
        sample_rate: f64,
        max_frames: u32,
        bus_data: Option<bus::PluginSharedData>,
    ) -> Self {
        let engine = Arc::clone(&shared.engine);
        engine.set_sample_rate(sample_rate as f32);
        let mut limiter = Limiter::default();
        limiter.set_sample_rate(sample_rate as f32);
        limiter.prepare(max_frames as usize);
        Self {
            shared,
            engine,
            limiter,
            last_params_version: 0,
            bus_data,
            fft_scratch: vec![0.0; max_frames as usize],
            fft_mag: vec![0.0; 1024],
            fft_analyzer: fft::SpectrumAnalyzer::new(max_frames as usize),
        }
    }

    fn process(&mut self, process: &mut Process) -> clap_process_status {
        let frames = process.frames_count() as usize;

        let kit_ready = self.engine.kit_ready.load(Ordering::Acquire);

        let mut out_outputs: [Option<&mut [f32]>; MAX_CHANNELS] = std::array::from_fn(|_| None);
        let output_count = process.audio_outputs_count() as usize;
        for out in 0..output_count.min(OUTPUT_PORT_COUNT) {
            let mut port = process.audio_outputs(out as u32);
            let (channel_offset, channel_count) = output_channel_range(out);
            if port.channel_count() >= 1 {
                unsafe {
                    let buf_l = std::slice::from_raw_parts_mut(port.data32(0).as_mut_ptr(), frames);
                    buf_l.fill(0.0);
                    out_outputs[channel_offset] = Some(buf_l);
                }
            }
            if channel_count == 2 && port.channel_count() >= 2 {
                unsafe {
                    let buf_r = std::slice::from_raw_parts_mut(port.data32(1).as_mut_ptr(), frames);
                    buf_r.fill(0.0);
                    out_outputs[channel_offset + 1] = Some(buf_r);
                }
            }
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
                        let raw_velocity = note.velocity() as f32;
                        if raw_velocity == 0.0 {
                            continue;
                        }
                        let note_num = note.key() as u8;
                        if let Some(idx) = self.engine.instrument_index_for_note(note_num) {
                            let vel_min =
                                self.shared.params.get(ParamId::VelocityMin) as f32 / 127.0;
                            let vel_max =
                                self.shared.params.get(ParamId::VelocityMax) as f32 / 127.0;
                            let velocity = raw_velocity.clamp(vel_min, vel_max);
                            if velocity >= vel_min {
                                self.engine.trigger(VoiceEvent {
                                    event_type: EventType::OnSet,
                                    instrument_index: idx,
                                    offset: header.time(),
                                    velocity: (velocity - vel_min) / (vel_max - vel_min).max(0.001),
                                });
                            }
                        }
                    }
                }
                CLAP_EVENT_NOTE_OFF => {}
                CLAP_EVENT_NOTE_CHOKE => {
                    if let Ok(note) = header.note() {
                        let note_num = note.key() as u8;
                        if let Some(idx) = self.engine.instrument_index_for_note(note_num) {
                            self.engine.trigger(VoiceEvent {
                                event_type: EventType::Choke,
                                instrument_index: idx,
                                offset: header.time(),
                                velocity: 0.0,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        for i in 0..events.size() {
            let header = unsafe { events.get_unchecked(i) };
            if header.space_id() != CLAP_CORE_EVENT_SPACE_ID {
                continue;
            }
            if header.r#type() != CLAP_EVENT_PARAM_VALUE as u16 {
                continue;
            }
            if let Ok(param) = header.param_value() {
                let raw: u32 = param.param_id().into();
                let incoming_val = param.value();
                if let Some(id) = ParamId::from_raw(raw) {
                    let incoming = sanitize_param_value(id, incoming_val);
                    if self.shared.has_local_param_override(id) {
                        let current = self.shared.params.get(id);
                        if (incoming - current).abs() > 1.0e-9 {
                            continue;
                        }
                        self.shared.clear_local_param_override(id);
                    }
                    self.shared.set_param_from_host(id, incoming);
                }
            }
        }

        let bypass = self.shared.params.get(ParamId::Bypass) >= 0.5;
        let params_version = self.shared.params_version();
        if params_version != self.last_params_version {
            self.engine.sync_params(&self.shared.params);
            self.last_params_version = params_version;
        }
        if !bypass && kit_ready {
            self.engine.render_outputs(frames, &mut out_outputs);
        }

        let gain = 10.0_f32.powf(self.shared.params.get(ParamId::MasterGain) as f32 * 0.05);
        for buf in out_outputs.iter_mut().flatten() {
            crate::simd::mul_inplace(buf, gain);
        }

        for pair in 0..STEREO_OUTPUT_PORT_COUNT {
            let left = pair * 2;
            let right = left + 1;
            let balance_id = match pair {
                0 => ParamId::Balance1,
                1 => ParamId::Balance2,
                2 => ParamId::Balance3,
                3 => ParamId::Balance4,
                4 => ParamId::Balance5,
                5 => ParamId::Balance6,
                6 => ParamId::Balance7,
                7 => ParamId::Balance8,
                8 => ParamId::Balance9,
                _ => continue,
            };
            let balance = self.shared.params.get(balance_id) as f32;
            let (left_gain, right_gain) = if balance < 0.0 {
                (1.0, 1.0 + balance)
            } else {
                (1.0 - balance, 1.0)
            };
            if let Some(Some(buf)) = out_outputs.get_mut(left) {
                crate::simd::mul_inplace(buf, left_gain);
            }
            if let Some(Some(buf)) = out_outputs.get_mut(right) {
                crate::simd::mul_inplace(buf, right_gain);
            }
        }

        let mut flat_slices: [&mut [f32]; MAX_CHANNELS] = std::array::from_fn(|_| &mut [][..]);
        let mut flat_count = 0;
        for buf in out_outputs.iter_mut().flatten() {
            flat_slices[flat_count] = buf;
            flat_count += 1;
        }

        let limiter_threshold = self.shared.params.get(ParamId::LimiterThreshold) as f32;
        self.limiter.set_enabled(limiter_threshold < 0.0);
        self.limiter.set_threshold_db(limiter_threshold);
        self.limiter
            .process_slices(&mut flat_slices[..flat_count], frames);

        if let Some(ref bus) = self.bus_data
            && bus::needs(bus::NEED_FFT)
        {
            self.fft_scratch[..frames].fill(0.0);
            let mut ch_count = 0;
            for buf in out_outputs.iter().flatten() {
                for i in 0..frames {
                    self.fft_scratch[i] += buf[i];
                }
                ch_count += 1;
            }
            if ch_count > 1 {
                for s in &mut self.fft_scratch[..frames] {
                    *s /= ch_count as f32;
                }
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

type Instance = crate::common::clap_harness::PluginInstance<SharedState, AudioProcessor, GuiBridge>;

impl SharedState {
    pub fn sample_rate_value(&self) -> f64 {
        48_000.0
    }

    fn load_kit(&self, path: String) {
        self.load_kit_internal(path, true, true);
    }

    fn restore_kit(&self, path: String) {
        self.load_kit_internal(path, false, false);
    }

    fn load_kit_internal(&self, path: String, mark_dirty: bool, auto_resolve_midimap: bool) {
        self.engine.kit_ready.store(false, Ordering::Release);

        *self.kit_path.write() = path.clone();
        *self.last_error.write() = None;
        self.active_channels.store(0, Ordering::Release);

        self.loading_progress.store(0, Ordering::Release);
        if mark_dirty {
            self.mark_dirty();
        }
        self.latency_changed();

        let engine = Arc::clone(&self.engine);
        engine.load_kit_async(path.clone());

        let mut variation = self.variation.read().clone();
        if auto_resolve_midimap
            && variation.is_empty()
            && let Some(inferred) = download::kit_variation_from_path(&path)
        {
            variation = inferred;
            *self.variation.write() = variation.clone();
            if mark_dirty {
                self.mark_dirty();
            }
        }
        if auto_resolve_midimap
            && let Some(kit_name) = download::kit_display_name_from_path(&path)
            && let Some(midimap_path) = download::resolve_midimap_xml(&kit_name, &variation)
        {
            let _ = self.engine.load_midimap(&midimap_path.to_string_lossy());
            *self.midimap_path.write() = midimap_path.to_string_lossy().into_owned();
            if mark_dirty {
                self.mark_dirty();
            }
        }

        self.rebuild_note_names();
    }

    fn restore_midimap(&self, path: String) {
        self.load_midimap_internal(path, false);
    }

    fn load_midimap_internal(&self, path: String, mark_dirty: bool) {
        match self.engine.load_midimap(&path) {
            Ok(()) => {
                *self.midimap_path.write() = path;
                *self.last_error.write() = None;
                if mark_dirty {
                    self.mark_dirty();
                }
                self.rebuild_note_names();
            }
            Err(err) => {
                *self.last_error.write() = Some(format!("Failed to load midimap: {err}"));
            }
        }
    }

    /// Captures the current runtime state (kit/midimap paths, variation, and
    /// all parameter values) as a serializable [`PluginState`].
    fn snapshot_state(&self) -> PluginState {
        PluginState::from_runtime(
            &self.params,
            self.kit_path.read().clone(),
            self.midimap_path.read().clone(),
            self.variation.read().clone(),
            self.state_id.read().clone(),
            self.active_channels.load(Ordering::Acquire),
        )
    }

    /// Applies a previously saved [`PluginState`] like CLAP session restore:
    /// parameter values, variation, channel count, and kit/midimap paths.
    /// When `reload` is set (and a kit path actually changed) the kit is
    /// reloaded from disk through the same async path as session restore;
    /// session restore passes `false` when no audio processor exists yet,
    /// since activation reloads the kit then.
    fn restore_saved_state(&self, state: &PluginState, reload: bool) {
        let saved_state_id = state.state_id.clone();

        let (kit_path, midimap_path, variation, active_channels) = state.apply(&self.params);
        self.bump_params_version();
        *self.variation.write() = variation;
        self.active_channels
            .store(active_channels, Ordering::Release);

        let current_kit_path = self.kit_path.read().clone();
        let current_midimap_path = self.midimap_path.read().clone();
        let kit_changed = kit_path != current_kit_path;
        let midimap_changed = midimap_path != current_midimap_path;

        *self.kit_path.write() = kit_path.clone();
        *self.midimap_path.write() = midimap_path.clone();

        if reload && !kit_path.is_empty() && kit_changed {
            self.restore_kit(kit_path.clone());
            if !midimap_path.is_empty() {
                self.restore_midimap(midimap_path.clone());
            }
        } else if reload && !midimap_path.is_empty() && midimap_changed {
            self.restore_midimap(midimap_path);
        }

        *self.state_id.write() = saved_state_id;
    }
}

impl crate::common::preset::PresetProvider for SharedState {
    const DIR_NAME: &'static str = "drums";
    const FORMAT: &'static str = "maolan-drums-preset";

    fn save_preset(&self, path: &std::path::Path) -> Result<(), std::string::String> {
        crate::common::preset::write_envelope(path, Self::FORMAT, None, &self.snapshot_state())
    }

    fn load_preset(&self, path: &std::path::Path) -> Result<(), std::string::String> {
        let envelope = crate::common::preset::read_envelope::<PluginState>(path, Self::FORMAT)?;
        self.restore_saved_state(&envelope.state, true);
        self.mark_dirty();
        Ok(())
    }
}

unsafe fn instance<'a>(plugin: *const clap_plugin) -> &'a mut Instance {
    unsafe {
        crate::common::clap_harness::instance::<SharedState, AudioProcessor, GuiBridge, ()>(plugin)
    }
}

impl SharedBase for SharedState {
    fn set_host(&self, host: *const clap_host) {
        self.host.store(host.cast_mut(), Ordering::Release);
    }

    fn clear_host(&self) {
        self.host.store(std::ptr::null_mut(), Ordering::Release);
    }

    fn set_sample_rate(&self, sample_rate: f64) {
        self.params_version.fetch_add(1, Ordering::Release);
        self.engine.set_sample_rate(sample_rate as f32);
    }
}

impl Processor<SharedState> for AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32, bus_data: Option<bus::PluginSharedData>) -> Self {
        AudioProcessor::new(
            Arc::new(SharedState::default()),
            sample_rate,
            max_frames,
            bus_data,
        )
    }

    fn new_with_shared(
        sample_rate: f64,
        max_frames: u32,
        bus_data: Option<bus::PluginSharedData>,
        shared: &Arc<SharedState>,
    ) -> Self {
        AudioProcessor::new(Arc::clone(shared), sample_rate, max_frames, bus_data)
    }

    fn reset(&mut self) {
        // Engine and limiter reset are handled by the plugin-level reset,
        // which has access to the voice-state seed.
    }

    fn process(&mut self, _shared: &SharedState, process: &mut Process) -> clap_process_status {
        AudioProcessor::process(self, process)
    }
}

unsafe extern "C-unwind" fn plugin_activate(
    plugin: *const clap_plugin,
    sample_rate: f64,
    _min_frames: u32,
    max_frames: u32,
) -> bool {
    if plugin.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let _shared = Arc::clone(&inst.shared);
    let engine = Arc::clone(&inst.shared.engine);

    let ptr_mix = inst as *const _ as usize as u64;
    let time_mix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let seed = time_mix.wrapping_add(ptr_mix);
    {
        let mut state = engine.audio_state.lock();
        state.reset(seed);
    }

    let bus_data = inst.bus_data;
    let next = Box::into_raw(Box::new(AudioProcessor::new(
        Arc::clone(&inst.shared),
        sample_rate,
        max_frames,
        bus_data,
    )));
    let old = inst.swap_processor(next);
    if !old.is_null() {
        inst.push_retired(old);
    }
    inst.store_active(true);

    let kit_path = inst.shared.kit_path.read().clone();
    let midimap_path = inst.shared.midimap_path.read().clone();
    let kit_loaded = !inst.shared.engine.kit.load(Ordering::Acquire).is_null();
    if !kit_path.is_empty() && !kit_loaded {
        inst.shared.restore_kit(kit_path);
        if !midimap_path.is_empty() {
            inst.shared.restore_midimap(midimap_path);
        }
    }
    inst.shared.latency_changed();
    true
}

unsafe extern "C-unwind" fn plugin_reset(plugin: *const clap_plugin) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    let seed = inst.shared.engine.random_seed.load(Ordering::Acquire);
    {
        let mut state = inst.shared.engine.audio_state.lock();
        state.reset(seed);
    }
    let ptr = inst.processor();
    if !ptr.is_null() {
        let processor = unsafe { &mut *ptr };
        processor.limiter.reset();
    }
}

unsafe extern "C-unwind" fn plugin_process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    if plugin.is_null() || process.is_null() {
        return CLAP_PROCESS_CONTINUE;
    }
    let inst = unsafe { instance(plugin) };
    let ptr = inst.processor();
    if ptr.is_null() {
        return CLAP_PROCESS_CONTINUE;
    }
    let processor = unsafe { &mut *ptr };
    let process_ptr = unsafe { NonNull::new_unchecked(process as *mut clap_process) };
    let mut process = unsafe { Process::new_unchecked(process_ptr) };
    processor.process(&mut process)
}

unsafe extern "C-unwind" fn plugin_on_main_thread(plugin: *const clap_plugin) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    inst.shared.engine.cleanup_retired();

    if !inst.shared.engine.is_loading.load(Ordering::Acquire) {
        let ep = inst.shared.engine.loading_progress.load(Ordering::Acquire);
        if ep < 100 {
            inst.shared
                .engine
                .loading_progress
                .store(100, Ordering::Release);
        }
    }

    inst.shared.loading_progress.store(
        inst.shared.engine.loading_progress.load(Ordering::Acquire),
        Ordering::Release,
    );

    if let Some(path) = inst.shared.pending_kit_path.write().take() {
        inst.shared.load_kit(path);
    }

    if !inst.shared.engine.is_loading.load(Ordering::Acquire) {
        if let Some(err) = inst.shared.engine.last_load_error.lock().take() {
            *inst.shared.last_error.write() = Some(err);
        }
        let kit_ptr = inst.shared.engine.kit.load(Ordering::Acquire);
        if !kit_ptr.is_null() {
            let num_channels = unsafe { &*kit_ptr }.channels.len().min(MAX_CHANNELS);
            inst.shared
                .active_channels
                .store(num_channels as u32, Ordering::Release);
        }
    }
}

fn param_text(id: ParamId, value: f64) -> String {
    match id {
        ParamId::EnableResampling => {
            if value >= 0.5 {
                "On".into()
            } else {
                "Off".into()
            }
        }
        ParamId::EnableNormalized => {
            if value >= 0.5 {
                "On".into()
            } else {
                "Off".into()
            }
        }
        ParamId::Bypass => {
            if value >= 0.5 {
                "On".into()
            } else {
                "Off".into()
            }
        }
        ParamId::RoundRobinMix => format!("{value:.2}"),
        _ => format!("{value:.2}"),
    }
}

fn parse_param_text(id: ParamId, text: &str) -> Option<f64> {
    match id {
        ParamId::EnableResampling | ParamId::EnableNormalized | ParamId::Bypass => {
            match text.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => Some(1.0),
                "off" | "false" | "0" => Some(0.0),
                _ => None,
            }
        }
        _ => text.parse().ok(),
    }
}

unsafe extern "C-unwind" fn ext_audio_ports_count(
    _plugin: *const clap_plugin,
    is_input: bool,
) -> u32 {
    if is_input {
        0
    } else {
        OUTPUT_PORT_COUNT as u32
    }
}

unsafe extern "C-unwind" fn ext_audio_ports_get(
    _plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if is_input || index >= OUTPUT_PORT_COUNT as u32 || info.is_null() {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = index;
    info.flags = CLAP_AUDIO_PORT_IS_MAIN;
    info.channel_count = output_channel_range(index as usize).1 as u32;
    info.in_place_pair = u32::MAX;
    let name = match index {
        0 => "Kick",
        1 => "Snare",
        2 => "HiHat",
        3 => "Toms",
        4 => "Ride",
        5 => "Crash",
        6 => "China/Splash",
        7 => "Ambience",
        8 => "Overhead",
        9 => "Kick Trigger",
        10 => "Snare Trigger",
        _ => "Out",
    };
    copy_str_to_array(name, &mut info.name);
    true
}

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

unsafe extern "C-unwind" fn ext_params_count(_plugin: *const clap_plugin) -> u32 {
    PARAMS.len() as u32
}

unsafe extern "C-unwind" fn ext_params_get_info(
    _plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    let Some(def) = PARAMS.get(index as usize) else {
        return false;
    };
    if info.is_null() {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = def.id as u16 as clap_id;
    info.flags = def.flags | CLAP_PARAM_REQUIRES_PROCESS;
    info.cookie = null_mut();
    info.min_value = def.min;
    info.max_value = def.max;
    info.default_value = def.default;
    copy_str_to_array(def.name, &mut info.name);
    copy_str_to_array(def.module, &mut info.module);
    true
}

unsafe extern "C-unwind" fn ext_params_get_value(
    plugin: *const clap_plugin,
    param_id: clap_id,
    out_value: *mut f64,
) -> bool {
    let Some(id) = ParamId::from_raw(param_id) else {
        return false;
    };
    if out_value.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let v = inst.shared.params.get(id);

    unsafe {
        *out_value = v;
    }
    true
}

unsafe extern "C-unwind" fn ext_params_value_to_text(
    _plugin: *const clap_plugin,
    param_id: clap_id,
    value: f64,
    out_buffer: *mut c_char,
    out_buffer_capacity: u32,
) -> bool {
    let Some(id) = ParamId::from_raw(param_id) else {
        return false;
    };
    if out_buffer.is_null() || out_buffer_capacity == 0 {
        return false;
    }
    let text = param_text(id, value);
    let bytes = text.as_bytes();
    let cap = out_buffer_capacity as usize;
    unsafe {
        std::ptr::write_bytes(out_buffer, 0, cap);
        for (i, &b) in bytes.iter().take(cap.saturating_sub(1)).enumerate() {
            *out_buffer.add(i) = b as c_char;
        }
    }
    true
}

unsafe extern "C-unwind" fn ext_params_text_to_value(
    _plugin: *const clap_plugin,
    param_id: clap_id,
    text: *const c_char,
    out_value: *mut f64,
) -> bool {
    let Some(id) = ParamId::from_raw(param_id) else {
        return false;
    };
    if text.is_null() || out_value.is_null() {
        return false;
    }
    let Ok(text) = unsafe { CStr::from_ptr(text) }.to_str() else {
        return false;
    };
    let Some(value) = parse_param_text(id, text) else {
        return false;
    };
    unsafe {
        *out_value = value;
    }
    true
}

unsafe extern "C-unwind" fn ext_params_flush(
    plugin: *const clap_plugin,
    in_events: *const clap_input_events,
    _out_events: *const clap_output_events,
) {
    if plugin.is_null() || in_events.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    let input = unsafe { InputEvents::new_unchecked(&*in_events) };
    for i in 0..input.size() {
        let header = unsafe { input.get_unchecked(i) };
        if header.space_id() != CLAP_CORE_EVENT_SPACE_ID {
            continue;
        }
        if header.r#type() != CLAP_EVENT_PARAM_VALUE as u16 {
            continue;
        }
        if let Ok(param) = header.param_value() {
            let raw: u32 = param.param_id().into();
            if let Some(id) = ParamId::from_raw(raw) {
                inst.shared
                    .set_param_from_host(id, sanitize_param_value(id, param.value()));
            }
        }
    }
}

unsafe extern "C-unwind" fn ext_state_save(
    plugin: *const clap_plugin,
    stream: *const clap_ostream,
) -> bool {
    if plugin.is_null() || stream.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };

    let state = inst.shared.snapshot_state();
    let Ok(bytes) = state.to_bytes() else {
        return false;
    };
    let mut stream = unsafe { OStream::new_unchecked(stream) };
    std::io::Write::write_all(&mut stream, &bytes).is_ok()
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
    if std::io::Read::read_to_end(&mut stream, &mut bytes).is_err() {
        return false;
    }
    let Ok(state) = PluginState::from_bytes(&bytes) else {
        return false;
    };

    let is_audio_instance = !inst.processor().is_null();
    inst.shared.restore_saved_state(&state, is_audio_instance);
    true
}

unsafe extern "C-unwind" fn ext_latency_get(plugin: *const clap_plugin) -> u32 {
    if plugin.is_null() {
        return 0;
    }
    let inst = unsafe { instance(plugin) };
    let sr = inst.shared.engine.sample_rate.load(Ordering::Acquire);
    let state = inst.shared.engine.audio_state.lock();
    let max_ms = state.latency_filter.max_ms;
    drop(state);
    (max_ms / 1000.0 * sr) as u32
}

unsafe extern "C-unwind" fn ext_tail_get(_plugin: *const clap_plugin) -> u32 {
    0
}

/// Bundle directory name for the `clap.resource-directory/1` collect handler:
/// the sanitized name of the source kit directory, suffixed with the unique
/// instance id so concurrent plugin instances never overwrite each other's
/// kits in the shared resource directory.
fn collect_bundle_name(kit_dir: &Path, instance_id: u64) -> String {
    let base = kit_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(resource_directory::sanitize_resource_name)
        .unwrap_or_else(|| String::from("kit"));
    format!("{base}-{instance_id}")
}

/// Returns the paths of all files in the loaded kit's directory tree,
/// relative to the shared resource directory, sorted lexicographically for
/// determinism. Empty when no kit lives inside the resource directory.
fn resource_files(shared: &SharedState) -> Vec<String> {
    let Some(dir) = shared.resource_dir.read().clone() else {
        return Vec::new();
    };
    let dir = Path::new(&dir);
    let kit_path = PathBuf::from(shared.kit_path.read().clone());
    if !resource_directory::resource_file_in_dir(dir, &kit_path) {
        return Vec::new();
    }
    let Some(kit_dir) = kit_path.parent() else {
        return Vec::new();
    };
    let mut files = Vec::new();
    resource_directory::collect_files_relative(dir, kit_dir, &mut files);
    files.sort();
    files
}

unsafe extern "C-unwind" fn ext_resource_directory_set_directory(
    plugin: *const clap_plugin,
    path: *const c_char,
    is_shared: bool,
) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    let dir = if path.is_null() {
        None
    } else {
        let path = unsafe { CStr::from_ptr(path) };
        match path.to_str() {
            Ok(path) if !path.is_empty() => Some(path.to_string()),
            _ => None,
        }
    };
    tracing::info!(?dir, is_shared, "Drums resource_directory set_directory");
    *inst.shared.resource_dir.write() = dir;
}

unsafe extern "C-unwind" fn ext_resource_directory_collect(plugin: *const clap_plugin, all: bool) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    let shared = &inst.shared;
    let Some(dir) = shared.resource_dir.read().clone() else {
        tracing::info!("Drums resource_directory collect: no resource directory set");
        return;
    };
    let dir = Path::new(&dir);
    let kit_path = shared.kit_path.read().clone();
    if kit_path.is_empty() {
        tracing::info!("Drums resource_directory collect: no kit loaded");
        return;
    }
    let kit_path = PathBuf::from(kit_path);
    if !kit_path.is_absolute() {
        tracing::info!(
            ?kit_path,
            "Drums resource_directory collect: kit path is not absolute"
        );
        return;
    }
    let Some(source_kit_dir) = kit_path.parent() else {
        tracing::info!(
            ?kit_path,
            "Drums resource_directory collect: invalid kit path"
        );
        return;
    };

    // A kit is a self-contained directory tree (XML plus audio files, in
    // possibly nested subdirectories), all referenced relative to the kit
    // directory, so collect copies the whole tree.
    let target_kit_dir = dir.join(collect_bundle_name(source_kit_dir, inst.shared.instance_id));

    // The bundle name carries this instance's own id, so an existing target
    // directory can only be a previous collect of this very instance. Remove
    // it to keep stale files from accumulating between collects.
    if target_kit_dir.is_dir()
        && let Err(err) = std::fs::remove_dir_all(&target_kit_dir)
    {
        tracing::warn!(
            ?target_kit_dir,
            %err,
            "Drums resource_directory collect: failed to clear previous kit directory"
        );
        return;
    }

    if let Err(err) = resource_directory::copy_dir_recursive(source_kit_dir, &target_kit_dir) {
        tracing::warn!(
            ?source_kit_dir,
            ?target_kit_dir,
            %err,
            "Drums resource_directory collect: kit copy failed"
        );
        let _ = std::fs::remove_dir_all(&target_kit_dir);
        return;
    }

    let midimap_path = shared.midimap_path.read().clone();
    if !midimap_path.is_empty() {
        let midimap = PathBuf::from(&midimap_path);
        if midimap.is_absolute() && midimap.starts_with(source_kit_dir) {
            // The midimap was copied with the tree; point the persisted path
            // at the corresponding file under the new kit directory.
            if let Ok(relative) = midimap.strip_prefix(source_kit_dir) {
                let new_midimap = target_kit_dir.join(relative);
                tracing::info!(
                    %midimap_path,
                    ?new_midimap,
                    "Drums resource_directory collect: relocated midimap into kit directory"
                );
                *shared.midimap_path.write() = new_midimap.to_string_lossy().into_owned();
            }
        } else {
            tracing::warn!(
                %midimap_path,
                "Drums resource_directory collect: midimap is outside the kit directory and is not collected"
            );
        }
    }

    // Kits are not always literally named "drumkit.xml"; preserve the XML
    // file name inside the copied tree.
    let Some(xml_name) = kit_path.file_name() else {
        tracing::info!(
            ?kit_path,
            "Drums resource_directory collect: invalid kit path"
        );
        return;
    };
    let new_kit_path = target_kit_dir.join(xml_name);
    tracing::info!(
        ?new_kit_path,
        all,
        "Drums resource_directory collect: switching kit to collected copy"
    );
    inst.shared
        .restore_kit(new_kit_path.to_string_lossy().into_owned());
}

unsafe extern "C-unwind" fn ext_resource_directory_get_files_count(
    plugin: *const clap_plugin,
) -> u32 {
    if plugin.is_null() {
        return 0;
    }
    let inst = unsafe { instance(plugin) };
    resource_files(&inst.shared).len() as u32
}

unsafe extern "C-unwind" fn ext_resource_directory_get_file_path(
    plugin: *const clap_plugin,
    index: u32,
    path: *mut c_char,
    path_size: u32,
) -> i32 {
    if plugin.is_null() || path.is_null() || path_size == 0 {
        return -1;
    }
    let inst = unsafe { instance(plugin) };
    let files = resource_files(&inst.shared);
    let Some(target) = files.get(index as usize) else {
        return -1;
    };
    let cstring = match std::ffi::CString::new(target.as_str()) {
        Ok(s) => s,
        Err(_) => return -1,
    };
    let bytes = cstring.as_bytes_with_nul();
    if bytes.len() > path_size as usize {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, path, bytes.len());
    }
    bytes.len() as i32
}

static RESOURCE_DIRECTORY_EXT: clap_plugin_resource_directory = clap_plugin_resource_directory {
    set_directory: Some(ext_resource_directory_set_directory),
    collect: Some(ext_resource_directory_collect),
    get_files_count: Some(ext_resource_directory_get_files_count),
    get_file_path: Some(ext_resource_directory_get_file_path),
};

unsafe extern "C-unwind" fn ext_gui_is_api_supported(
    _plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    if api.is_null() {
        return false;
    }
    let api = unsafe { CStr::from_ptr(api) };
    crate::drums::gui::is_api_supported(api, is_floating)
}

unsafe extern "C-unwind" fn ext_gui_get_preferred_api(
    _plugin: *const clap_plugin,
    api: *mut *const c_char,
    is_floating: *mut bool,
) -> bool {
    if api.is_null() || is_floating.is_null() {
        return false;
    }
    let preferred = crate::drums::gui::preferred_api();
    unsafe {
        *api = preferred.as_ptr();
        *is_floating = false;
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_create(
    plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    if plugin.is_null() {
        return false;
    }
    let inst = unsafe { instance(plugin) };
    let api = unsafe { CStr::from_ptr(api) };
    inst.gui_bridge.lock().create(
        Arc::clone(&inst.shared),
        Arc::clone(&inst.shared.engine),
        api,
        is_floating,
    )
}

unsafe extern "C-unwind" fn ext_gui_destroy(plugin: *const clap_plugin) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    inst.gui_bridge.lock().destroy();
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
    inst.gui_bridge.lock().hide()
}

unsafe extern "C-unwind" fn ext_gui_get_size(
    _plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    if width.is_null() || height.is_null() {
        return false;
    }
    unsafe {
        *width = crate::drums::gui::EDITOR_WIDTH;
        *height = crate::drums::gui::EDITOR_HEIGHT;
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_set_scale(_plugin: *const clap_plugin, _scale: f64) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_gui_can_resize(_plugin: *const clap_plugin) -> bool {
    false
}

unsafe extern "C-unwind" fn ext_gui_get_resize_hints(
    _plugin: *const clap_plugin,
    _hints: *mut clap_gui_resize_hints,
) -> bool {
    false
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

    let parent = if api == crate::drums::gui::preferred_api() {
        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd"))]
        {
            crate::drums::gui::ParentWindowHandle::X11(unsafe { window.clap_window__.x11 as usize })
        }
        #[cfg(target_os = "windows")]
        {
            crate::drums::gui::ParentWindowHandle::Win32(unsafe { window.clap_window__.win32 })
        }
        #[cfg(target_os = "macos")]
        {
            crate::drums::gui::ParentWindowHandle::Cocoa(unsafe { window.clap_window__.cocoa })
        }
        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd"
        )))]
        {
            return false;
        }
    } else {
        return false;
    };
    inst.gui_bridge.lock().set_parent(
        Arc::clone(&inst.shared),
        Arc::clone(&inst.shared.engine),
        parent,
    )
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

unsafe extern "C-unwind" fn ext_note_name_count(plugin: *const clap_plugin) -> u32 {
    if plugin.is_null() {
        return 0;
    }
    let inst = unsafe { instance(plugin) };
    inst.shared.note_names.lock().len() as u32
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
    let names = inst.shared.note_names.lock();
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

static AUDIO_PORTS_EXT: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(ext_audio_ports_count),
    get: Some(ext_audio_ports_get),
};

static NOTE_PORTS_EXT: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(ext_note_ports_count),
    get: Some(ext_note_ports_get),
};

static NOTE_NAME_EXT: clap_plugin_note_name = clap_plugin_note_name {
    count: Some(ext_note_name_count),
    get: Some(ext_note_name_get),
};

static PARAMS_EXT: clap_plugin_params = clap_plugin_params {
    count: Some(ext_params_count),
    get_info: Some(ext_params_get_info),
    get_value: Some(ext_params_get_value),
    value_to_text: Some(ext_params_value_to_text),
    text_to_value: Some(ext_params_text_to_value),
    flush: Some(ext_params_flush),
};

static STATE_EXT: clap_plugin_state = clap_plugin_state {
    save: Some(ext_state_save),
    load: Some(ext_state_load),
};

static LATENCY_EXT: clap_plugin_latency = clap_plugin_latency {
    get: Some(ext_latency_get),
};

static TAIL_EXT: clap_plugin_tail = clap_plugin_tail {
    get: Some(ext_tail_get),
};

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
    plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    if plugin.is_null() || id.is_null() {
        return null();
    }
    let id = unsafe { CStr::from_ptr(id) };
    if id == maolan_clap::ffi::CLAP_EXT_AUDIO_PORTS {
        &raw const AUDIO_PORTS_EXT as *const _ as *const c_void
    } else if id == maolan_clap::ffi::CLAP_EXT_NOTE_PORTS {
        &raw const NOTE_PORTS_EXT as *const _ as *const c_void
    } else if id == maolan_clap::ffi::CLAP_EXT_PARAMS {
        &raw const PARAMS_EXT as *const _ as *const c_void
    } else if id == maolan_clap::ffi::CLAP_EXT_STATE {
        &raw const STATE_EXT as *const _ as *const c_void
    } else if id == maolan_clap::ffi::CLAP_EXT_LATENCY {
        &raw const LATENCY_EXT as *const _ as *const c_void
    } else if id == maolan_clap::ffi::CLAP_EXT_TAIL {
        &raw const TAIL_EXT as *const _ as *const c_void
    } else if id == maolan_clap::ffi::CLAP_EXT_GUI {
        &raw const GUI_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_NOTE_NAME {
        &raw const NOTE_NAME_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_RESOURCE_DIRECTORY {
        &raw const RESOURCE_DIRECTORY_EXT as *const _ as *const c_void
    } else {
        null()
    }
}

unsafe fn create_plugin_impl(
    host: *const clap_host,
    plugin_id: *const c_char,
) -> *const clap_plugin {
    if host.is_null() || plugin_id.is_null() {
        return null();
    }
    let plugin_id = unsafe { CStr::from_ptr(plugin_id) };
    if plugin_id != unsafe { CStr::from_ptr(PLUGIN_ID.as_ptr().cast()) } {
        return null();
    }
    let bus_data =
        bus::PluginSharedData::new(bus::PluginType::Drums).with_fft(bus::FftData::default());
    let shared = Arc::new(SharedState::default());
    shared.set_host(host);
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
        activate: Some(plugin_activate),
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
        reset: Some(plugin_reset),
        process: Some(plugin_process),
        get_extension: Some(plugin_get_extension),
        on_main_thread: Some(plugin_on_main_thread),
    });
    Box::into_raw(plugin)
}

const PORTS: crate::common::clap_harness::PortConfig = crate::common::clap_harness::PortConfig {
    inputs: crate::common::clap_harness::PortDesc {
        count: 1,
        channel_count: 1,
        port_type: crate::common::clap_harness::CLAP_PORT_MONO_REF,
        names: &["in"],
    },
    outputs: crate::common::clap_harness::PortDesc {
        count: 0,
        channel_count: 1,
        port_type: crate::common::clap_harness::CLAP_PORT_MONO_REF,
        names: &[],
    },
};

/// # Safety
///
/// The returned pointer is valid for the lifetime of the program and points to
/// a static CLAP plugin descriptor.
pub unsafe fn descriptor_ptr() -> *const clap_plugin_descriptor {
    &raw const DESCRIPTOR.0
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
    unsafe { create_plugin_impl(host, plugin_id) }
}

fn copy_str_to_array<const N: usize>(source: &str, target: &mut [c_char; N]) {
    target.fill(0);
    for (dst, src) in target.iter_mut().zip(source.as_bytes().iter().copied()) {
        *dst = src as c_char;
    }
}

impl crate::common::clap_harness::GuiHooks<SharedState> for GuiBridge {
    type Parent = crate::drums::gui::ParentWindowHandle;

    fn is_api_supported(api: &CStr, is_floating: bool) -> bool {
        crate::drums::gui::is_api_supported(api, is_floating)
    }

    fn preferred_api() -> &'static CStr {
        crate::drums::gui::preferred_api()
    }

    fn editor_size() -> (u32, u32) {
        (
            crate::drums::gui::EDITOR_WIDTH,
            crate::drums::gui::EDITOR_HEIGHT,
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
                Some(crate::drums::gui::ParentWindowHandle::X11(unsafe {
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
                Some(crate::drums::gui::ParentWindowHandle::Win32(unsafe {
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
                Some(crate::drums::gui::ParentWindowHandle::Cocoa(unsafe {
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
        GuiBridge::create(
            self,
            shared.clone(),
            Arc::clone(&shared.engine),
            api,
            is_floating,
        )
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
        GuiBridge::set_parent(self, shared.clone(), Arc::clone(&shared.engine), parent)
    }

    fn show(&mut self) -> bool {
        GuiBridge::show(self)
    }

    fn hide(&mut self, _shared: Arc<SharedState>) -> bool {
        GuiBridge::hide(self)
    }
}

#[cfg(test)]
mod tests {
    use super::{SharedState, collect_bundle_name, resource_files};
    use std::path::{Path, PathBuf};

    #[test]
    fn collect_bundle_name_sanitizes_dir_name_and_appends_instance_id() {
        assert_eq!(
            collect_bundle_name(Path::new("/kits/My Rock Kit"), 3),
            "My_Rock_Kit-3"
        );
        assert_eq!(collect_bundle_name(Path::new("/kits/808!"), 12), "808-12");
    }

    #[test]
    fn collect_bundle_name_falls_back_to_kit_without_dir_name() {
        assert_eq!(collect_bundle_name(Path::new("/"), 1), "kit-1");
        assert_eq!(
            collect_bundle_name(Path::new("/tmp/no_extension"), 2),
            "no_extension-2"
        );
    }

    #[test]
    fn resource_files_is_empty_when_kit_lives_outside_resource_dir() {
        let shared = SharedState::default();
        *shared.resource_dir.write() = Some(String::from("/session/data"));
        *shared.kit_path.write() = String::from("/kits/Rock/drumkit.xml");
        assert!(resource_files(&shared).is_empty());

        let shared = SharedState::default();
        *shared.kit_path.write() = String::from("/session/data/Rock/drumkit.xml");
        assert!(resource_files(&shared).is_empty());
    }

    #[test]
    fn resource_files_enumerates_kit_tree_sorted_relative_to_resource_dir() {
        let dir = std::env::temp_dir().join(format!(
            "maolan_drums_resource_files_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let kit_dir = dir.join("Rock-7");
        std::fs::create_dir_all(kit_dir.join("samples/kick")).unwrap();
        std::fs::write(kit_dir.join("drumkit.xml"), b"<kit>").unwrap();
        std::fs::write(kit_dir.join("samples/kick/kick.wav"), b"kick").unwrap();
        std::fs::write(kit_dir.join("midimap.xml"), b"<map>").unwrap();
        std::fs::write(dir.join("unrelated.txt"), b"other").unwrap();

        let shared = SharedState::default();
        *shared.resource_dir.write() = Some(dir.to_string_lossy().into_owned());
        *shared.kit_path.write() = kit_dir.join("drumkit.xml").to_string_lossy().into_owned();
        assert_eq!(
            resource_files(&shared),
            vec![
                Path::new("Rock-7")
                    .join("drumkit.xml")
                    .to_string_lossy()
                    .into_owned(),
                Path::new("Rock-7")
                    .join("midimap.xml")
                    .to_string_lossy()
                    .into_owned(),
                Path::new("Rock-7")
                    .join("samples")
                    .join("kick")
                    .join("kick.wav")
                    .to_string_lossy()
                    .into_owned(),
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resource_files_uses_kit_dir_of_nonstandard_xml_name() {
        let dir: PathBuf = std::env::temp_dir().join(format!(
            "maolan_drums_resource_files_xml_name_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let kit_dir = dir.join("Fusion-2");
        std::fs::create_dir_all(&kit_dir).unwrap();
        std::fs::write(kit_dir.join("My Kit.xml"), b"<kit>").unwrap();

        let shared = SharedState::default();
        *shared.resource_dir.write() = Some(dir.to_string_lossy().into_owned());
        *shared.kit_path.write() = kit_dir.join("My Kit.xml").to_string_lossy().into_owned();
        assert_eq!(
            resource_files(&shared),
            vec![
                Path::new("Fusion-2")
                    .join("My Kit.xml")
                    .to_string_lossy()
                    .into_owned()
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
