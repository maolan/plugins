use std::{
    collections::{HashMap, HashSet},
    ffi::{CStr, c_char, c_void},
    io::{Read, Write},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering},
    },
    thread::JoinHandle,
};

#[cfg(target_os = "macos")]
use maolan_clap::ffi::CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
use maolan_clap::ffi::CLAP_WINDOW_API_WIN32;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use maolan_clap::ffi::CLAP_WINDOW_API_X11;
use maolan_clap::{
    events::{EventBuilder, InputEvents, OutputEvents},
    ffi::{
        CLAP_AUDIO_PORT_IS_MAIN, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI,
        CLAP_EVENT_NOTE_EXPRESSION, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, CLAP_EXT_AUDIO_PORTS,
        CLAP_EXT_GUI, CLAP_EXT_NOTE_NAME, CLAP_EXT_NOTE_PORTS, CLAP_EXT_PARAMS,
        CLAP_EXT_RESOURCE_DIRECTORY, CLAP_EXT_STATE, CLAP_INVALID_ID, CLAP_NOTE_DIALECT_MIDI,
        CLAP_NOTE_EXPRESSION_BRIGHTNESS, CLAP_NOTE_EXPRESSION_PAN, CLAP_NOTE_EXPRESSION_PRESSURE,
        CLAP_NOTE_EXPRESSION_TUNING, CLAP_NOTE_EXPRESSION_VOLUME, CLAP_PLUGIN_FEATURE_INSTRUMENT,
        CLAP_PLUGIN_FEATURE_MONO, CLAP_PLUGIN_FEATURE_STEREO, CLAP_PORT_MONO,
        CLAP_PROCESS_CONTINUE, CLAP_VERSION, clap_audio_port_info, clap_host, clap_host_gui,
        clap_host_note_name, clap_host_params, clap_host_state, clap_id, clap_istream,
        clap_note_name, clap_note_port_info, clap_ostream, clap_plugin, clap_plugin_audio_ports,
        clap_plugin_descriptor, clap_plugin_gui, clap_plugin_note_name, clap_plugin_note_ports,
        clap_plugin_params, clap_plugin_resource_directory, clap_plugin_state, clap_process_status,
        clap_window,
    },
    process::Process,
    stream::{IStream, OStream},
};
use parking_lot::{Mutex, RwLock};
use portable_atomic::AtomicF32;
use portable_atomic::AtomicF64;

use crate::common::filter::{FilterParams, FilterSubtype, FilterType};
use crate::common::lfo::{LfoShape, LfoSyncMode, LfoTriggerMode};
use crate::common::param_store::ParamStore;
use crate::common::resource_directory::resource_file_in_dir;
use crate::common::state::{PluginState, SamplerZoneEditState};
use crate::common::{copy_str_to_array, param_events::ParamGesture};
use crate::sampler::{
    dsp::{
        engine::SamplerEngine,
        group::Group,
        mod_matrix::{ModMatrix, ModSource, ModTarget},
        part::Part,
        patch::Patch,
        sample::{Sample, load_audio},
        sfz::{export_patch_to_sfz, sanitize_export_name},
        voice::LfoParams,
        zone::{SampleEditState, Zone},
    },
    gui::GuiBridge,
    load_status::SamplerLoadStatus,
    loader::{InstrumentCache, PresetInfo, load_instrument_file_with_preset},
    params::{PARAMS, ParamId, sanitize_param_value},
    state::{AtomicArc, SampleGroup, SampleZone},
};

const PLUGIN_ID: &[u8] = b"rs.maolan.sampler\0";
const PLUGIN_NAME: &[u8] = b"Maolan Sampler\0";
const PLUGIN_VENDOR: &[u8] = b"Maolan\0";
const PLUGIN_URL: &[u8] = b"\0";
const PLUGIN_VERSION: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
const PLUGIN_DESCRIPTION: &[u8] = b"Polyphonic sample player\0";

/// Process-wide counter handing out unique instance ids for bundle naming.
static INSTANCE_COUNTER: AtomicU64 = AtomicU64::new(0);

const FEATURE_INSTRUMENT: *const c_char = CLAP_PLUGIN_FEATURE_INSTRUMENT.as_ptr();
const FEATURE_MONO: *const c_char = CLAP_PLUGIN_FEATURE_MONO.as_ptr();
const FEATURE_STEREO: *const c_char = CLAP_PLUGIN_FEATURE_STEREO.as_ptr();

struct SyncFeatureList([*const c_char; 4]);
unsafe impl Sync for SyncFeatureList {}

struct SyncDescriptor(clap_plugin_descriptor);
unsafe impl Sync for SyncDescriptor {}

static FEATURES: SyncFeatureList =
    SyncFeatureList([FEATURE_INSTRUMENT, FEATURE_MONO, FEATURE_STEREO, null()]);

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

#[derive(Debug)]
pub struct SharedState {
    sample_rate: AtomicF64,
    host: AtomicPtr<clap_host>,
    pub params: ParamStore<ParamId>,
    params_version: AtomicU64,
    zones_version: AtomicU64,
    patch_version: AtomicU64,
    pending_param_notifications: Vec<AtomicBool>,
    pending_gesture_begin: Vec<AtomicBool>,
    pending_gesture_end: Vec<AtomicBool>,
    gesture_active: [AtomicBool; ParamId::COUNT],
    pub zones: AtomicArc<Vec<SampleZone>>,
    pub groups: AtomicArc<Vec<SampleGroup>>,
    /// Output bus names; index 0 is the always-present "Main" bus.
    pub output_names: AtomicArc<Vec<String>>,
    pub patch: AtomicArc<Patch>,
    pub edited_zone_edits: Mutex<HashMap<usize, SampleEditState>>,
    pub load_status: Mutex<SamplerLoadStatus>,
    pub load_error: Mutex<Option<String>>,
    pub load_log: Mutex<Vec<String>>,
    pub instrument_path: Mutex<Option<std::path::PathBuf>>,
    pub sf2_presets: Mutex<Vec<PresetInfo>>,
    pub selected_sf2_preset: Mutex<Option<usize>>,
    /// Session resource directory pushed by the host through
    /// `clap.resource-directory/1`, `None` until the host sets one.
    pub resource_dir: RwLock<Option<String>>,
    /// Process-unique id used to make resource-directory bundle names
    /// collision-safe across plugin instances.
    instance_id: u64,
    instrument_cache: InstrumentCache,
    /// Handle to the background instrument-loader thread, if one is running.
    /// Kept so the plugin can wait for it to finish before the library is unloaded.
    load_thread: Mutex<Option<JoinHandle<()>>>,
    /// Latest GUI-generated note-on event encoded as `(sequence << 16) | (velocity << 8) | note`.
    pending_note_on: AtomicU64,
    /// Latest GUI-generated note-off event encoded as `(sequence << 16) | note`.
    pending_note_off: AtomicU64,
    /// Monotonically increasing sequence number for GUI note events.
    note_sequence: AtomicU64,
    output_level_left_db: AtomicF32,
    output_level_right_db: AtomicF32,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            sample_rate: AtomicF64::new(48_000.0),
            host: AtomicPtr::new(null_mut()),
            params: ParamStore::default(),
            params_version: AtomicU64::new(1),
            zones_version: AtomicU64::new(1),
            patch_version: AtomicU64::new(1),
            pending_param_notifications: (0..ParamId::COUNT)
                .map(|_| AtomicBool::new(false))
                .collect(),
            pending_gesture_begin: (0..ParamId::COUNT)
                .map(|_| AtomicBool::new(false))
                .collect(),
            pending_gesture_end: (0..ParamId::COUNT)
                .map(|_| AtomicBool::new(false))
                .collect(),
            gesture_active: std::array::from_fn(|_| AtomicBool::new(false)),
            zones: AtomicArc::default(),
            groups: AtomicArc::default(),
            output_names: AtomicArc::new(Arc::new(vec![String::from("Main")])),
            patch: AtomicArc::default(),
            edited_zone_edits: Mutex::new(HashMap::new()),
            load_status: Mutex::new(SamplerLoadStatus::Empty),
            load_error: Mutex::new(None),
            load_log: Mutex::new(Vec::new()),
            instrument_path: Mutex::new(None),
            sf2_presets: Mutex::new(Vec::new()),
            selected_sf2_preset: Mutex::new(None),
            resource_dir: RwLock::new(None),
            instance_id: INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed),
            instrument_cache: InstrumentCache::new(),
            load_thread: Mutex::new(None),
            pending_note_on: AtomicU64::new(0),
            pending_note_off: AtomicU64::new(0),
            note_sequence: AtomicU64::new(1),
            output_level_left_db: AtomicF32::new(-90.0),
            output_level_right_db: AtomicF32::new(-90.0),
        }
    }
}

impl SharedState {
    #[allow(dead_code)]
    fn sample_rate(&self) -> f32 {
        self.sample_rate.load(Ordering::Acquire) as f32
    }

    pub fn output_levels_db(&self) -> [f32; 2] {
        [
            self.output_level_left_db.load(Ordering::Relaxed),
            self.output_level_right_db.load(Ordering::Relaxed),
        ]
    }

    fn set_output_levels_db(&self, left: f32, right: f32) {
        self.output_level_left_db
            .store(left.clamp(-90.0, 20.0), Ordering::Relaxed);
        self.output_level_right_db
            .store(right.clamp(-90.0, 20.0), Ordering::Relaxed);
    }

    pub fn set_param_outbound_only(&self, id: ParamId, value: f64) {
        self.params.set(id, sanitize_param_value(id, value));
        self.bump_params_version();
        self.pending_param_notifications[id.as_index()].store(true, Ordering::Release);
        self.request_flush();
        self.mark_dirty();
    }

    pub fn mark_gesture_begin_pending(&self, id: ParamId) {
        self.pending_gesture_begin[id.as_index()].store(true, Ordering::Release);
        self.gesture_active[id.as_index()].store(true, Ordering::Release);
        self.mark_dirty();
    }

    pub fn mark_gesture_end_pending(&self, id: ParamId) {
        self.pending_gesture_end[id.as_index()].store(true, Ordering::Release);
        self.gesture_active[id.as_index()].store(false, Ordering::Release);
        self.mark_dirty();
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

    pub fn request_audio_ports_rescan(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(get_extension) = (*host).get_extension else {
                return;
            };
            let ext = get_extension(host, c"clap.audio-ports".as_ptr());
            if ext.is_null() {
                return;
            }
            let audio_ports = &*(ext as *const maolan_clap::ffi::clap_host_audio_ports);
            if let Some(rescan) = audio_ports.rescan {
                rescan(host, maolan_clap::ffi::CLAP_AUDIO_PORTS_RESCAN_LIST);
            }
        }
    }

    pub fn output_names(&self) -> Arc<Vec<String>> {
        self.output_names.load()
    }

    /// Appends a new output bus with a unique "Bus N" name.
    pub fn add_output(&self) {
        let mut names = (*self.output_names.load()).clone();
        if names.len() >= MAX_SAMPLER_BUSES {
            return;
        }
        names.push(unique_bus_name(names.len(), &names));
        self.output_names.store(Arc::new(names));
        self.request_audio_ports_rescan();
        self.mark_dirty();
    }

    /// Renames an output bus. The "Main" bus (index 0) is not renamable; an
    /// empty name falls back to "Bus {index}".
    pub fn rename_output(&self, index: usize, name: String) {
        let mut names = (*self.output_names.load()).clone();
        if index == 0 || index >= names.len() {
            return;
        }
        let trimmed = name.trim();
        names[index] = if trimmed.is_empty() {
            unique_bus_name(index, &names)
        } else {
            trimmed.to_string()
        };
        self.output_names.store(Arc::new(names));
        self.request_audio_ports_rescan();
        self.mark_dirty();
    }

    /// Removes an output bus and renumbers zone/group assignments: users of
    /// the removed bus fall back to Main (0), higher buses shift down by one.
    pub fn remove_output(&self, index: usize) {
        let mut names = (*self.output_names.load()).clone();
        if index == 0 || index >= names.len() {
            return;
        }
        names.remove(index);
        self.output_names.store(Arc::new(names));

        let renumber = |output: &mut u16| {
            *output = if *output as usize == index {
                0
            } else if *output as usize > index {
                (*output as usize - 1).min(MAX_SAMPLER_BUSES - 1) as u16
            } else {
                *output
            };
        };
        let mut zones = (*self.zones.load()).clone();
        for zone in &mut zones {
            renumber(&mut zone.output);
        }
        self.zones.store(Arc::new(zones));
        let mut groups = (*self.groups.load()).clone();
        for group in &mut groups {
            renumber(&mut group.output);
        }
        self.groups.store(Arc::new(groups));

        self.bump_zones_version();
        self.request_audio_ports_rescan();
        self.mark_dirty();
    }

    /// Removes output buses that are not assigned to any zone or group.
    /// Main (bus 0) is always preserved.
    pub fn clean_up_outputs(&self) {
        let names = self.output_names.load();
        let mut used = vec![false; names.len()];
        if let Some(main) = used.first_mut() {
            *main = true;
        }
        for zone in self.zones.load().iter() {
            if let Some(bus) = used.get_mut(zone.output as usize) {
                *bus = true;
            }
        }
        for group in self.groups.load().iter() {
            if let Some(bus) = used.get_mut(group.output as usize) {
                *bus = true;
            }
        }

        for index in (1..names.len()).rev() {
            if !used[index] {
                self.remove_output(index);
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

    fn request_process(&self) {
        let host = self.host.load(Ordering::Acquire);
        if host.is_null() {
            return;
        }
        unsafe {
            let Some(request_process) = (*host).request_process else {
                return;
            };
            request_process(host);
        }
    }

    pub fn send_note_on(&self, note: u8, velocity: u8) {
        let seq = self.note_sequence.fetch_add(1, Ordering::Relaxed);
        let encoded = (seq << 16) | ((velocity as u64) << 8) | (note as u64);
        self.pending_note_on.store(encoded, Ordering::Release);
        self.request_process();
    }

    pub fn set_edited_zone_edits(&self, zone_index: usize, edits: SampleEditState) {
        if edits.is_default() {
            self.edited_zone_edits.lock().remove(&zone_index);
        } else {
            self.edited_zone_edits.lock().insert(zone_index, edits);
        }
        self.bump_patch_version();
        self.request_process();
        self.mark_dirty();
    }

    pub fn clear_edited_zone_edits(&self, zone_index: usize) {
        if self.edited_zone_edits.lock().remove(&zone_index).is_some() {
            self.bump_patch_version();
            self.request_process();
        }
    }

    pub fn send_note_off(&self, note: u8) {
        let seq = self.note_sequence.fetch_add(1, Ordering::Relaxed);
        let encoded = (seq << 16) | (note as u64);
        self.pending_note_off.store(encoded, Ordering::Release);
        self.request_process();
    }

    fn drain_pending_note_on(&self) -> Option<(u8, u8)> {
        let encoded = self.pending_note_on.swap(0, Ordering::Acquire);
        if encoded == 0 {
            return None;
        }
        let note = (encoded & 0xFF) as u8;
        let velocity = ((encoded >> 8) & 0xFF) as u8;
        Some((note, velocity))
    }

    fn drain_pending_note_off(&self) -> Option<u8> {
        let encoded = self.pending_note_off.swap(0, Ordering::Acquire);
        if encoded == 0 {
            return None;
        }
        Some((encoded & 0xFF) as u8)
    }

    pub fn mark_dirty(&self) {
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

    fn bump_params_version(&self) {
        self.params_version.fetch_add(1, Ordering::Release);
    }

    fn params_version(&self) -> u64 {
        self.params_version.load(Ordering::Acquire)
    }

    pub fn bump_zones_version(&self) {
        self.zones_version.fetch_add(1, Ordering::Release);
    }

    pub fn zones_version(&self) -> u64 {
        self.zones_version.load(Ordering::Acquire)
    }

    pub fn bump_patch_version(&self) {
        self.patch_version.fetch_add(1, Ordering::Release);
    }

    pub fn patch_version(&self) -> u64 {
        self.patch_version.load(Ordering::Acquire)
    }

    pub fn note_names_changed(&self) {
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

    fn set_gesture_active(&self, id: ParamId, active: bool) {
        self.gesture_active[id.as_index()].store(active, Ordering::Release);
    }

    fn is_gesture_active(&self, id: ParamId) -> bool {
        self.gesture_active[id.as_index()].load(Ordering::Acquire)
    }

    fn set_param_from_host(&self, id: ParamId, value: f64) {
        self.params.set(id, value);
        self.bump_params_version();
        self.pending_param_notifications[id.as_index()].store(true, Ordering::Release);
    }

    /// Load an SFZ or SF2 file off the audio thread and atomically publish the
    /// resulting patch to the engine.
    pub fn load_file(self: Arc<Self>, path: std::path::PathBuf) {
        self.load_file_with_preset(path, None);
    }

    /// Load an SFZ or SF2 file, selecting an SF2 preset by index when supplied.
    pub fn load_file_with_preset(
        self: Arc<Self>,
        path: std::path::PathBuf,
        preset_index: Option<usize>,
    ) {
        self.edited_zone_edits.lock().clear();
        self.load_file_with_preset_dirty(path, preset_index, true);
    }

    fn restore_file_with_preset(
        self: Arc<Self>,
        path: std::path::PathBuf,
        preset_index: Option<usize>,
    ) {
        self.load_file_with_preset_dirty(path, preset_index, false);
    }

    fn load_file_with_preset_dirty(
        self: Arc<Self>,
        path: std::path::PathBuf,
        preset_index: Option<usize>,
        mark_dirty: bool,
    ) {
        // Wait for any previous load to finish before starting a new one so we
        // never have multiple loader threads racing over the same SharedState.
        self.wait_for_load_thread();

        *self.load_status.lock() = SamplerLoadStatus::Parsing;
        self.load_error.lock().take();
        self.load_log
            .lock()
            .push(format!("Loading {}", path.display()));
        *self.instrument_path.lock() = Some(path.clone());
        *self.selected_sf2_preset.lock() = preset_index;
        self.sf2_presets.lock().clear();
        let sample_rate = self.sample_rate.load(Ordering::Acquire) as f32;
        let shared = Arc::clone(&self);
        let handle = std::thread::spawn(move || {
            let status = {
                let shared = Arc::clone(&shared);
                move |s| {
                    shared.load_log.lock().push(load_status_message(&s));
                    *shared.load_status.lock() = s;
                }
            };
            match load_instrument_file_with_preset(
                &path,
                sample_rate,
                preset_index,
                &shared.instrument_cache,
                status,
            ) {
                Ok(instrument) => {
                    *shared.sf2_presets.lock() = instrument.presets;
                    *shared.selected_sf2_preset.lock() = instrument.selected_preset;
                    let patch = instrument.patch;
                    for (index, value) in &patch.main_params {
                        if let Some(def) = PARAMS.get(*index as usize) {
                            shared.params.set(def.id, value.clamp(def.min, def.max));
                        }
                    }
                    if !patch.main_params.is_empty() {
                        shared.bump_params_version();
                    }
                    shared
                        .zones
                        .store(Arc::new(build_zones_from_patch(patch.as_ref())));
                    shared
                        .groups
                        .store(Arc::new(build_groups_from_patch(patch.as_ref())));
                    {
                        let mut names = (*shared.output_names.load()).clone();
                        let needed = required_output_bus_count(
                            &names,
                            &shared.groups.load(),
                            &shared.zones.load(),
                        );
                        extend_output_names(&mut names, needed);
                        shared.output_names.store(Arc::new(names));
                    }
                    shared.request_audio_ports_rescan();
                    shared.bump_zones_version();
                    shared.patch.store(patch);
                    shared.bump_patch_version();
                    shared.note_names_changed();
                    *shared.load_error.lock() = None;
                    if mark_dirty {
                        shared.mark_dirty();
                    }
                }
                Err(e) => {
                    *shared.load_status.lock() = SamplerLoadStatus::Error(e.clone());
                    *shared.load_error.lock() = Some(e.clone());
                    shared
                        .load_log
                        .lock()
                        .push(format!("Error: {}", path.display()));
                    shared.load_log.lock().push(e);
                }
            }
        });
        *self.load_thread.lock() = Some(handle);
    }

    /// Wait for a running loader thread to finish and clear its handle.
    fn wait_for_load_thread(&self) {
        if let Some(handle) = self.load_thread.lock().take() {
            let _ = handle.join();
        }
    }

    pub fn reload_file(self: Arc<Self>) {
        let Some(path) = self.instrument_path.lock().clone() else {
            return;
        };
        let preset_index = *self.selected_sf2_preset.lock();
        self.load_file_with_preset(path, preset_index);
    }

    /// Captures the current runtime state (all parameter values plus the
    /// instrument path, selected SF2 preset, and zone edits) as a
    /// serializable [`PluginState`]. Only the instrument path and selected
    /// SF2 preset are persisted; the zone and group data is rebuilt by
    /// reloading the instrument on restore. Including every zone in the saved
    /// state makes the state blob too large for the plugin-host scratch
    /// buffer (64 KiB), which causes the DAW to store a null state and the
    /// drumkit to disappear after reopening the session.
    fn snapshot_state(&self) -> PluginState {
        let mut state = PluginState::from_runtime(&self.params);
        state.sampler_instrument_path = self
            .instrument_path
            .lock()
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        state.sampler_sf2_preset = *self.selected_sf2_preset.lock();
        state.sampler_zone_edits = self
            .edited_zone_edits
            .lock()
            .iter()
            .map(|(zone_index, edits)| SamplerZoneEditState {
                zone_index: *zone_index,
                actions: edits.actions.clone(),
            })
            .collect();
        let output_names = self.output_names.load();
        if output_names.len() > 1 {
            state.sampler_output_names = (*output_names).clone();
        }
        state
    }

    /// Applies a previously saved [`PluginState`] like CLAP session restore:
    /// parameter values and zone edits first, then the instrument reload
    /// (which rebuilds zones/groups from the file) when a path was saved.
    fn restore_saved_state(self: &Arc<Self>, state: PluginState) {
        state.apply(&self.params);
        {
            let mut names = state.sampler_output_names.clone();
            names.truncate(MAX_SAMPLER_BUSES);
            if names.is_empty() {
                names.push(String::from("Main"));
            }
            // Bus 0 is the always-present main output.
            names[0] = String::from("Main");
            self.output_names.store(Arc::new(names));
        }
        {
            let mut edits = self.edited_zone_edits.lock();
            edits.clear();
            for zone_edit in &state.sampler_zone_edits {
                edits.insert(
                    zone_edit.zone_index,
                    SampleEditState {
                        actions: zone_edit.actions.clone(),
                    },
                );
            }
        }
        if let Some(path) = state.sampler_instrument_path {
            let path = expand_tilde(std::path::PathBuf::from(path));
            Arc::clone(self).restore_file_with_preset(path, state.sampler_sf2_preset);
        }
    }

    /// Import an SFZ or SF2 file and merge its groups/zones into the currently
    /// loaded instrument without replacing it.
    pub fn import_file(self: Arc<Self>, path: std::path::PathBuf) {
        self.wait_for_load_thread();

        *self.load_status.lock() = SamplerLoadStatus::Parsing;
        self.load_error.lock().take();
        self.load_log
            .lock()
            .push(format!("Importing {}", path.display()));
        let sample_rate = self.sample_rate.load(Ordering::Acquire) as f32;
        let shared = Arc::clone(&self);
        let handle = std::thread::spawn(move || {
            let status = {
                let shared = Arc::clone(&shared);
                move |s| {
                    shared.load_log.lock().push(load_status_message(&s));
                    *shared.load_status.lock() = s;
                }
            };
            match load_instrument_file_with_preset(
                &path,
                sample_rate,
                None,
                &shared.instrument_cache,
                status,
            ) {
                Ok(instrument) => {
                    let imported_patch = instrument.patch;
                    let existing_patch = shared.patch.load();
                    let merged_patch =
                        merge_imported_patch(existing_patch.as_ref(), imported_patch.as_ref());
                    shared
                        .zones
                        .store(Arc::new(build_zones_from_patch(&merged_patch)));
                    shared
                        .groups
                        .store(Arc::new(build_groups_from_patch(&merged_patch)));
                    {
                        let mut names = (*shared.output_names.load()).clone();
                        let needed = required_output_bus_count(
                            &names,
                            &shared.groups.load(),
                            &shared.zones.load(),
                        );
                        extend_output_names(&mut names, needed);
                        shared.output_names.store(Arc::new(names));
                    }
                    shared.request_audio_ports_rescan();
                    shared.bump_zones_version();
                    shared.patch.store(Arc::new(merged_patch));
                    shared.bump_patch_version();
                    shared.note_names_changed();
                    *shared.load_error.lock() = None;
                    shared.mark_dirty();
                    shared.load_log.lock().push(format!(
                        "Imported {}: {} samples, {} zones",
                        instrument.name, instrument.sample_count, instrument.zone_count
                    ));
                }
                Err(e) => {
                    *shared.load_status.lock() = SamplerLoadStatus::Error(e.clone());
                    *shared.load_error.lock() = Some(e.clone());
                    shared.load_log.lock().push(format!("Import error: {}", e));
                }
            }
        });
        *self.load_thread.lock() = Some(handle);
    }
}

fn make_unique_name(base: &str, used: &HashSet<String>) -> String {
    if !used.contains(base) {
        return base.to_string();
    }
    let mut index = 2;
    loop {
        let candidate = format!("{base} {index}");
        if !used.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}

pub(crate) fn merge_imported_patch(existing: &Patch, imported: &Patch) -> Patch {
    let mut merged = existing.clone();

    if merged.parts.is_empty() {
        merged.parts.push(Part::default());
    }

    let mut used_group_names: HashSet<String> = merged
        .parts
        .iter()
        .flat_map(|part| part.groups.iter().map(|group| group.name.clone()))
        .collect();
    let mut used_zone_names: HashSet<String> = merged
        .parts
        .iter()
        .flat_map(|part| {
            part.groups
                .iter()
                .flat_map(|group| group.zones.iter().map(|zone| zone.name.clone()))
        })
        .collect();

    let target_groups = &mut merged.parts[0].groups;
    for part in &imported.parts {
        for group in &part.groups {
            let mut group = group.clone();
            let base_name = if group.name.is_empty() {
                String::from("Imported")
            } else {
                group.name.clone()
            };
            group.name = make_unique_name(&base_name, &used_group_names);
            used_group_names.insert(group.name.clone());

            for zone in &mut group.zones {
                let base_zone = if zone.name.is_empty() {
                    String::from("Imported Zone")
                } else {
                    zone.name.clone()
                };
                zone.name = make_unique_name(&base_zone, &used_zone_names);
                used_zone_names.insert(zone.name.clone());
            }

            target_groups.push(group);
        }
    }

    merged
}

fn load_status_message(status: &SamplerLoadStatus) -> String {
    match status {
        SamplerLoadStatus::Empty => "No instrument loaded".to_string(),
        SamplerLoadStatus::Parsing => "Parsing instrument".to_string(),
        SamplerLoadStatus::LoadingSamples { loaded, total } => {
            format!("Loading samples {loaded}/{total}")
        }
        SamplerLoadStatus::Resampling => "Resampling samples".to_string(),
        SamplerLoadStatus::Ready {
            name,
            sample_count,
            zone_count,
        } => format!("Ready: {name} ({sample_count} samples, {zone_count} zones)"),
        SamplerLoadStatus::Error(message) => format!("Error: {message}"),
    }
}

#[derive(Default)]
struct DirtyFlags {
    master_gain: bool,
    master_pan: bool,
    amp_eg: bool,
    filter: bool,
    filter2: bool,
    filter_eg: bool,
    filter2_eg: bool,
    feg: bool,
    eg2: bool,
    eg3: bool,
    eg4: bool,
    eg5: bool,
    lfo1: bool,
    lfo2: bool,
    lfo3: bool,
    lfo4: bool,
    lfo5: bool,
    lfo6: bool,
    modulations: bool,
}

fn apply_param_id(
    _state: &mut AudioProcessor,
    id: ParamId,
    _value: f64,
    dirty: &mut DirtyFlags,
) -> bool {
    match id {
        ParamId::MasterGain => {
            dirty.master_gain = true;
            true
        }
        ParamId::MasterPan => {
            dirty.master_pan = true;
            true
        }
        ParamId::AmpAttack | ParamId::AmpDecay | ParamId::AmpSustain | ParamId::AmpRelease => {
            dirty.amp_eg = true;
            true
        }
        ParamId::PitchBendUp | ParamId::PitchBendDown => {
            // Patch-level configuration, no per-block DSP setter.
            true
        }
        ParamId::FilterType
        | ParamId::FilterSubtype
        | ParamId::FilterCutoff
        | ParamId::FilterResonance
        | ParamId::FilterKeyTrack
        | ParamId::FilterDrive
        | ParamId::FilterEnabled => {
            dirty.filter = true;
            true
        }
        ParamId::Filter2Type
        | ParamId::Filter2Subtype
        | ParamId::Filter2Cutoff
        | ParamId::Filter2Resonance
        | ParamId::Filter2KeyTrack
        | ParamId::Filter2Drive
        | ParamId::Filter2Enabled => {
            dirty.filter2 = true;
            true
        }
        ParamId::FilterEgAmount => {
            dirty.filter_eg = true;
            true
        }
        ParamId::Filter2EgAmount => {
            dirty.filter2_eg = true;
            true
        }
        ParamId::FilterAttack
        | ParamId::FilterDecay
        | ParamId::FilterSustain
        | ParamId::FilterRelease => {
            dirty.feg = true;
            true
        }
        ParamId::Eg2Attack | ParamId::Eg2Decay | ParamId::Eg2Sustain | ParamId::Eg2Release => {
            dirty.eg2 = true;
            true
        }
        ParamId::Eg3Attack | ParamId::Eg3Decay | ParamId::Eg3Sustain | ParamId::Eg3Release => {
            dirty.eg3 = true;
            true
        }
        ParamId::Eg4Attack | ParamId::Eg4Decay | ParamId::Eg4Sustain | ParamId::Eg4Release => {
            dirty.eg4 = true;
            true
        }
        ParamId::Eg5Attack | ParamId::Eg5Decay | ParamId::Eg5Sustain | ParamId::Eg5Release => {
            dirty.eg5 = true;
            true
        }
        ParamId::Lfo1Rate
        | ParamId::Lfo1Amount
        | ParamId::Lfo1Shape
        | ParamId::Lfo1Enabled
        | ParamId::Lfo1Deform
        | ParamId::Lfo1Phase
        | ParamId::Lfo1Trigger
        | ParamId::Lfo1Unipolar
        | ParamId::Lfo1SyncMode => {
            dirty.lfo1 = true;
            true
        }
        ParamId::Lfo2Rate
        | ParamId::Lfo2Amount
        | ParamId::Lfo2Shape
        | ParamId::Lfo2Enabled
        | ParamId::Lfo2Deform
        | ParamId::Lfo2Phase
        | ParamId::Lfo2Trigger
        | ParamId::Lfo2Unipolar
        | ParamId::Lfo2SyncMode => {
            dirty.lfo2 = true;
            true
        }
        ParamId::Lfo3Rate
        | ParamId::Lfo3Amount
        | ParamId::Lfo3Shape
        | ParamId::Lfo3Enabled
        | ParamId::Lfo3Deform
        | ParamId::Lfo3Phase
        | ParamId::Lfo3Trigger
        | ParamId::Lfo3Unipolar
        | ParamId::Lfo3SyncMode => {
            dirty.lfo3 = true;
            true
        }
        ParamId::Lfo4Rate
        | ParamId::Lfo4Amount
        | ParamId::Lfo4Shape
        | ParamId::Lfo4Enabled
        | ParamId::Lfo4Deform
        | ParamId::Lfo4Phase
        | ParamId::Lfo4Trigger
        | ParamId::Lfo4Unipolar
        | ParamId::Lfo4SyncMode => {
            dirty.lfo4 = true;
            true
        }
        ParamId::Lfo5Rate
        | ParamId::Lfo5Amount
        | ParamId::Lfo5Shape
        | ParamId::Lfo5Enabled
        | ParamId::Lfo5Deform
        | ParamId::Lfo5Phase
        | ParamId::Lfo5Trigger
        | ParamId::Lfo5Unipolar
        | ParamId::Lfo5SyncMode => {
            dirty.lfo5 = true;
            true
        }
        ParamId::Lfo6Rate
        | ParamId::Lfo6Amount
        | ParamId::Lfo6Shape
        | ParamId::Lfo6Enabled
        | ParamId::Lfo6Deform
        | ParamId::Lfo6Phase
        | ParamId::Lfo6Trigger
        | ParamId::Lfo6Unipolar
        | ParamId::Lfo6SyncMode => {
            dirty.lfo6 = true;
            true
        }
        ParamId::ModRoute1Source
        | ParamId::ModRoute1Target
        | ParamId::ModRoute1Depth
        | ParamId::ModRoute2Source
        | ParamId::ModRoute2Target
        | ParamId::ModRoute2Depth
        | ParamId::ModRoute3Source
        | ParamId::ModRoute3Target
        | ParamId::ModRoute3Depth
        | ParamId::ModRoute4Source
        | ParamId::ModRoute4Target
        | ParamId::ModRoute4Depth
        | ParamId::ModRoute5Source
        | ParamId::ModRoute5Target
        | ParamId::ModRoute5Depth
        | ParamId::ModRoute6Source
        | ParamId::ModRoute6Target
        | ParamId::ModRoute6Depth => {
            dirty.modulations = true;
            true
        }
    }
}

const MOD_ROUTES: [(ParamId, ParamId, ParamId); 6] = [
    (
        ParamId::ModRoute1Source,
        ParamId::ModRoute1Target,
        ParamId::ModRoute1Depth,
    ),
    (
        ParamId::ModRoute2Source,
        ParamId::ModRoute2Target,
        ParamId::ModRoute2Depth,
    ),
    (
        ParamId::ModRoute3Source,
        ParamId::ModRoute3Target,
        ParamId::ModRoute3Depth,
    ),
    (
        ParamId::ModRoute4Source,
        ParamId::ModRoute4Target,
        ParamId::ModRoute4Depth,
    ),
    (
        ParamId::ModRoute5Source,
        ParamId::ModRoute5Target,
        ParamId::ModRoute5Depth,
    ),
    (
        ParamId::ModRoute6Source,
        ParamId::ModRoute6Target,
        ParamId::ModRoute6Depth,
    ),
];

fn build_global_mod_matrix(params: &ParamStore<ParamId>) -> ModMatrix {
    let mut matrix = ModMatrix::default();
    for (index, (source_id, target_id, depth_id)) in MOD_ROUTES.iter().enumerate() {
        matrix.set_route(
            index,
            ModSource::from_u8(params.get(*source_id) as u8),
            ModTarget::from_u8(params.get(*target_id) as u8),
            params.get(*depth_id) as f32,
        );
    }
    matrix
}

fn apply_param_events_sampler(
    shared: &SharedState,
    events: &InputEvents<'_>,
    sanitize: impl Fn(ParamId, f64) -> f64,
    changed: &mut [Option<(ParamId, f64)>; 32],
) -> bool {
    use maolan_clap::ffi::{
        CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_GESTURE_BEGIN, CLAP_EVENT_PARAM_GESTURE_END,
        CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_gesture,
    };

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
                        let incoming = sanitize(id, param.value());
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

fn emit_pending_param_events_to_host_sampler(
    shared: &SharedState,
    out_events: &mut OutputEvents<'_>,
) {
    use maolan_clap::{events::ParamValue, id::ClapId};

    for id in ParamId::all() {
        let index = id.as_index();
        if shared.pending_gesture_begin[index].swap(false, Ordering::AcqRel) {
            let begin = ParamGesture::begin(ClapId::from(index as u16));
            if out_events.try_push(begin).is_err() {
                shared.pending_gesture_begin[index].store(true, Ordering::Release);
                return;
            }
        }
        if shared.pending_param_notifications[index].swap(false, Ordering::AcqRel) {
            let event_builder = ParamValue::build()
                .param_id(ClapId::from(index as u16))
                .value(shared.params.get(id));
            let event = event_builder.event();
            if out_events.try_push(event).is_err() {
                shared.pending_param_notifications[index].store(true, Ordering::Release);
                return;
            }
        }
        if shared.pending_gesture_end[index].swap(false, Ordering::AcqRel) {
            let end = ParamGesture::end(ClapId::from(index as u16));
            if out_events.try_push(end).is_err() {
                shared.pending_gesture_end[index].store(true, Ordering::Release);
                return;
            }
        }
    }
}

fn peak_db(samples: &[f32]) -> f32 {
    let peak = crate::simd::peak_abs(samples);
    if peak > 0.0 {
        20.0 * peak.log10()
    } else {
        -90.0
    }
}

fn lfo_params(store: &ParamStore<ParamId>, index: usize) -> LfoParams {
    let (rate, amount, shape, enabled, deform, phase, trigger, unipolar, sync_mode) = match index {
        0 => (
            ParamId::Lfo1Rate,
            ParamId::Lfo1Amount,
            ParamId::Lfo1Shape,
            ParamId::Lfo1Enabled,
            ParamId::Lfo1Deform,
            ParamId::Lfo1Phase,
            ParamId::Lfo1Trigger,
            ParamId::Lfo1Unipolar,
            ParamId::Lfo1SyncMode,
        ),
        1 => (
            ParamId::Lfo2Rate,
            ParamId::Lfo2Amount,
            ParamId::Lfo2Shape,
            ParamId::Lfo2Enabled,
            ParamId::Lfo2Deform,
            ParamId::Lfo2Phase,
            ParamId::Lfo2Trigger,
            ParamId::Lfo2Unipolar,
            ParamId::Lfo2SyncMode,
        ),
        2 => (
            ParamId::Lfo3Rate,
            ParamId::Lfo3Amount,
            ParamId::Lfo3Shape,
            ParamId::Lfo3Enabled,
            ParamId::Lfo3Deform,
            ParamId::Lfo3Phase,
            ParamId::Lfo3Trigger,
            ParamId::Lfo3Unipolar,
            ParamId::Lfo3SyncMode,
        ),
        3 => (
            ParamId::Lfo4Rate,
            ParamId::Lfo4Amount,
            ParamId::Lfo4Shape,
            ParamId::Lfo4Enabled,
            ParamId::Lfo4Deform,
            ParamId::Lfo4Phase,
            ParamId::Lfo4Trigger,
            ParamId::Lfo4Unipolar,
            ParamId::Lfo4SyncMode,
        ),
        4 => (
            ParamId::Lfo5Rate,
            ParamId::Lfo5Amount,
            ParamId::Lfo5Shape,
            ParamId::Lfo5Enabled,
            ParamId::Lfo5Deform,
            ParamId::Lfo5Phase,
            ParamId::Lfo5Trigger,
            ParamId::Lfo5Unipolar,
            ParamId::Lfo5SyncMode,
        ),
        _ => (
            ParamId::Lfo6Rate,
            ParamId::Lfo6Amount,
            ParamId::Lfo6Shape,
            ParamId::Lfo6Enabled,
            ParamId::Lfo6Deform,
            ParamId::Lfo6Phase,
            ParamId::Lfo6Trigger,
            ParamId::Lfo6Unipolar,
            ParamId::Lfo6SyncMode,
        ),
    };

    LfoParams {
        rate: store.get(rate) as f32,
        amount: store.get(amount) as f32,
        shape: LfoShape::from_u8(store.get(shape) as u8),
        enabled: store.get(enabled) >= 0.5,
        deform: store.get(deform) as f32,
        phase: store.get(phase) as f32,
        trigger: LfoTriggerMode::from_u8(store.get(trigger) as u8),
        unipolar: store.get(unipolar) >= 0.5,
        sync_mode: LfoSyncMode::from_u8(store.get(sync_mode) as u8),
        delay: 0.0,
        fade: 0.0,
    }
}

struct FilterParamIds {
    filter_type: ParamId,
    subtype: ParamId,
    cutoff: ParamId,
    resonance: ParamId,
    eg_amount: ParamId,
    key_tracking: ParamId,
    drive: ParamId,
    enabled: ParamId,
}

fn filter_params(store: &ParamStore<ParamId>, ids: FilterParamIds) -> FilterParams {
    FilterParams {
        filter_type: FilterType::from_u8(store.get(ids.filter_type) as u8),
        subtype: FilterSubtype::from_u8(store.get(ids.subtype) as u8),
        cutoff: store.get(ids.cutoff) as f32,
        resonance: store.get(ids.resonance) as f32,
        eg_amount: store.get(ids.eg_amount) as f32,
        key_tracking: store.get(ids.key_tracking) as f32,
        vel_tracking: 0.0,
        drive: store.get(ids.drive) as f32,
        enabled: store.get(ids.enabled) >= 0.5,
    }
}

pub(crate) fn build_zones_from_patch(patch: &Patch) -> Vec<SampleZone> {
    let mut zones = Vec::new();
    for part in &patch.parts {
        for group in &part.groups {
            for zone in &group.zones {
                let mut sample_zone = SampleZone::new_basic(
                    zone.name.clone(),
                    zone.files.clone(),
                    zone.key_low as usize,
                    zone.key_high as usize,
                    zone.vel_low,
                    zone.vel_high,
                    group.name.clone(),
                );
                sample_zone.root_key = zone.root_key;
                sample_zone.key_fade_low = zone.key_fade_low;
                sample_zone.key_fade_high = zone.key_fade_high;
                sample_zone.vel_fade_low = zone.vel_fade_low;
                sample_zone.vel_fade_high = zone.vel_fade_high;
                sample_zone.key_fade_in = zone.key_fade_in;
                sample_zone.key_fade_out = zone.key_fade_out;
                sample_zone.vel_fade_in = zone.vel_fade_in;
                sample_zone.vel_fade_out = zone.vel_fade_out;
                sample_zone.pitch_offset = zone.pitch_offset;
                sample_zone.key_tracking = zone.key_tracking;
                sample_zone.velocity_curve = zone.velocity_curve;
                sample_zone.key_tracking_curve = zone.key_tracking_curve;
                sample_zone.gain_db = zone.gain_db;
                sample_zone.pan = zone.pan;
                sample_zone.output = zone.output;
                sample_zone.width = zone.width;
                sample_zone.position = zone.position;
                sample_zone.amp_keytrack_db = zone.amp_keytrack_db;
                sample_zone.reverse = zone.reverse;
                sample_zone.play_mode = zone.play_mode;
                sample_zone.loop_mode = zone.loop_mode;
                sample_zone.loop_direction = zone.loop_direction;
                sample_zone.loop_start = zone.loop_start;
                sample_zone.loop_end = zone.loop_end;
                sample_zone.loop_count = zone.loop_count;
                sample_zone.loop_crossfade = zone.loop_crossfade;
                sample_zone.start_offset = zone.start_offset;
                sample_zone.offset_random = zone.offset_random;
                sample_zone.end_offset = zone.end_offset;
                sample_zone.delay = zone.delay;
                sample_zone.delay_random = zone.delay_random;
                sample_zone.pitch_bend_up = zone.pitch_bend_up;
                sample_zone.pitch_bend_down = zone.pitch_bend_down;
                sample_zone.variant_mode = zone.variant_mode;
                sample_zone.channel_low = zone.channel_low;
                sample_zone.channel_high = zone.channel_high;
                sample_zone.pitch_bend_low = zone.pitch_bend_low;
                sample_zone.pitch_bend_high = zone.pitch_bend_high;
                sample_zone.cc_conditions = zone.cc_conditions.clone();
                sample_zone.random_low = zone.random_low;
                sample_zone.random_high = zone.random_high;
                sample_zone.seq_length = zone.seq_length;
                sample_zone.seq_position = zone.seq_position;
                sample_zone.off_by = zone.off_by;
                sample_zone.off_mode = zone.off_mode;
                sample_zone.amp_veltrack = zone.amp_veltrack;
                sample_zone.count = zone.count;
                sample_zone.mod_matrix = zone.mod_matrix.clone();
                sample_zone.extra_sfz_opcodes = zone.extra_sfz_opcodes.clone();
                zones.push(sample_zone);
            }
        }
    }
    zones
}

pub(crate) fn build_groups_from_patch(patch: &Patch) -> Vec<SampleGroup> {
    let mut groups = Vec::new();
    for part in &patch.parts {
        for group in &part.groups {
            if !groups
                .iter()
                .any(|existing: &SampleGroup| existing.name == group.name)
            {
                let mut sample_group = SampleGroup::new(group.name.clone());
                sample_group.poly_limit = group.poly_limit;
                sample_group.exclusive_group = group.exclusive_group;
                sample_group.gain_db = group.gain_db;
                sample_group.pan = group.pan;
                sample_group.output = group.output;
                sample_group.extra_sfz_opcodes = group.extra_sfz_opcodes.clone();
                sample_group.sw_last = group.sw_last;
                sample_group.sw_down = group.sw_down;
                sample_group.sw_up = group.sw_up;
                sample_group.sw_previous = group.sw_previous;
                sample_group.sw_lolast = group.sw_lolast;
                sample_group.sw_hilast = group.sw_hilast;
                sample_group.sw_default = group.sw_default;
                sample_group.sw_label = group.sw_label.clone();
                sample_group.eg1_params = group.eg1_params;
                sample_group.eg2_params = group.eg2_params;
                sample_group.lfo1_params = group.lfo1_params;
                sample_group.lfo2_params = group.lfo2_params;
                sample_group.lfo3_params = group.lfo3_params;
                sample_group.lfo4_params = group.lfo4_params;
                sample_group.filter_params = group.filter_params;
                sample_group.mod_matrix = group.mod_matrix.clone();
                groups.push(sample_group);
            }
        }
    }
    groups
}

/// Copies the GUI-editable metadata of a `SampleZone` onto a DSP `Zone`.
fn apply_editable_zone_metadata(zone: &mut Zone, editable: &SampleZone) {
    zone.name = editable.name.clone();
    zone.files = editable.files.clone();
    zone.key_low = editable.start_note.min(127) as u8;
    zone.key_high = editable.end_note.min(127) as u8;
    zone.vel_low = editable.vel_low;
    zone.vel_high = editable.vel_high;
    zone.root_key = editable.root_key;
    zone.key_fade_low = editable.key_fade_low;
    zone.key_fade_high = editable.key_fade_high;
    zone.vel_fade_low = editable.vel_fade_low;
    zone.vel_fade_high = editable.vel_fade_high;
    zone.key_fade_in = editable.key_fade_in;
    zone.key_fade_out = editable.key_fade_out;
    zone.vel_fade_in = editable.vel_fade_in;
    zone.vel_fade_out = editable.vel_fade_out;
    zone.pitch_offset = editable.pitch_offset;
    zone.key_tracking = editable.key_tracking;
    zone.velocity_curve = editable.velocity_curve;
    zone.key_tracking_curve = editable.key_tracking_curve;
    zone.gain_db = editable.gain_db;
    zone.pan = editable.pan;
    zone.output = editable.output;
    zone.width = editable.width;
    zone.position = editable.position;
    zone.amp_keytrack_db = editable.amp_keytrack_db;
    zone.reverse = editable.reverse;
    zone.play_mode = editable.play_mode;
    zone.loop_mode = editable.loop_mode;
    zone.loop_direction = editable.loop_direction;
    zone.loop_start = editable.loop_start;
    zone.loop_end = editable.loop_end;
    zone.loop_count = editable.loop_count;
    zone.loop_crossfade = editable.loop_crossfade;
    zone.start_offset = editable.start_offset;
    zone.offset_random = editable.offset_random;
    zone.end_offset = editable.end_offset;
    zone.delay = editable.delay;
    zone.delay_random = editable.delay_random;
    zone.pitch_bend_up = editable.pitch_bend_up;
    zone.pitch_bend_down = editable.pitch_bend_down;
    zone.variant_mode = editable.variant_mode;
    zone.channel_low = editable.channel_low;
    zone.channel_high = editable.channel_high;
    zone.pitch_bend_low = editable.pitch_bend_low;
    zone.pitch_bend_high = editable.pitch_bend_high;
    zone.cc_conditions = editable.cc_conditions.clone();
    zone.random_low = editable.random_low;
    zone.random_high = editable.random_high;
    zone.seq_length = editable.seq_length;
    zone.seq_position = editable.seq_position;
    zone.off_by = editable.off_by;
    zone.off_mode = editable.off_mode;
    zone.amp_veltrack = editable.amp_veltrack;
    zone.count = editable.count;
    zone.mod_matrix = editable.mod_matrix.clone();
    zone.extra_sfz_opcodes = editable.extra_sfz_opcodes.clone();
}

/// Builds the patch that represents the current instrument state, merging the
/// GUI-editable zone/group metadata on top of the loaded patch. Shared by the
/// GUI SFZ export and the `clap.resource-directory/1` collect handler so both
/// always export exactly the same patch.
pub(crate) fn build_export_patch(shared: &SharedState) -> Patch {
    let base_patch = shared.patch.load();
    let editable_zones = shared.zones.load();
    if editable_zones.is_empty() {
        let mut patch = (*base_patch).clone();
        patch.main_params = main_param_snapshot(shared);
        return patch;
    }

    let mut source_zones: Vec<Zone> = base_patch
        .parts
        .iter()
        .flat_map(|part| part.groups.iter())
        .flat_map(|group| group.zones.iter().cloned())
        .collect();

    let mut groups: Vec<Group> = shared
        .groups
        .load()
        .iter()
        .map(|group| Group {
            name: group.name.clone(),
            poly_limit: group.poly_limit,
            exclusive_group: group.exclusive_group,
            gain_db: group.gain_db,
            pan: group.pan,
            output: group.output,
            extra_sfz_opcodes: group.extra_sfz_opcodes.clone(),
            sw_last: group.sw_last,
            sw_down: group.sw_down,
            sw_up: group.sw_up,
            sw_previous: group.sw_previous,
            sw_lolast: group.sw_lolast,
            sw_hilast: group.sw_hilast,
            sw_default: group.sw_default,
            sw_label: group.sw_label.clone(),
            eg1_params: group.eg1_params,
            eg2_params: group.eg2_params,
            lfo1_params: group.lfo1_params,
            lfo2_params: group.lfo2_params,
            lfo3_params: group.lfo3_params,
            lfo4_params: group.lfo4_params,
            filter_params: group.filter_params,
            mod_matrix: group.mod_matrix.clone(),
            ..Default::default()
        })
        .collect();

    for editable in editable_zones.iter() {
        let group_index = match groups.iter().position(|group| group.name == editable.group) {
            Some(index) => index,
            None => {
                groups.push(Group {
                    name: editable.group.clone(),
                    ..Default::default()
                });
                groups.len() - 1
            }
        };

        let mut zone = source_zones
            .drain(..1)
            .next()
            .or_else(|| {
                editable.files.first().and_then(|path| {
                    load_audio(path).ok().map(|sample| {
                        let mut zone = Zone::new_round_robin(
                            editable.name.clone(),
                            sample,
                            ((editable.start_note + editable.end_note) / 2).min(127) as u8,
                            (editable.start_note as u8, editable.end_note as u8),
                            (editable.vel_low, editable.vel_high),
                            Vec::new(),
                        );
                        zone.files = editable.files.clone();
                        zone
                    })
                })
            })
            .unwrap_or_default();
        apply_editable_zone_metadata(&mut zone, editable);
        groups[group_index].zones.push(zone);
    }

    Patch {
        main_params: main_param_snapshot(shared),
        parts: vec![Part {
            groups,
            ..base_patch.parts.first().cloned().unwrap_or_default()
        }],
        ..(*base_patch).clone()
    }
}

pub(crate) const MAX_SAMPLER_BUSES: usize = 1024;

/// Builds a bus name like "Bus 3" that does not collide with existing names.
fn unique_bus_name(index: usize, names: &[String]) -> String {
    let base = format!("Bus {index}");
    if !names.iter().any(|name| name == &base) {
        return base;
    }
    let mut suffix = 2;
    loop {
        let candidate = format!("{base} ({suffix})");
        if !names.iter().any(|name| name == &candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

/// Grows the bus name list with unique placeholders until it covers `min_len`
/// buses, so instrument files referencing `output=` indices beyond the user's
/// buses still get dedicated ports.
fn extend_output_names(names: &mut Vec<String>, min_len: usize) {
    let target = min_len.clamp(1, MAX_SAMPLER_BUSES);
    while names.len() < target {
        names.push(unique_bus_name(names.len(), names));
    }
}

/// Label for an output bus shown in port names and the GUI.
pub(crate) fn output_bus_label(names: &[String], index: usize) -> String {
    if index == 0 {
        return String::from("Main");
    }
    match names.get(index) {
        Some(name) if !name.trim().is_empty() => name.clone(),
        _ => format!("Bus {index}"),
    }
}

/// Main-panel plugin parameters captured for SFZ export as
/// `maolan_param_<index>` opcodes, restored on import.
fn main_param_snapshot(shared: &SharedState) -> Vec<(u32, f64)> {
    PARAMS
        .iter()
        .map(|def| (def.id.as_index() as u32, shared.params.get(def.id)))
        .collect()
}

pub(crate) fn required_output_bus_count(
    names: &[String],
    groups: &[SampleGroup],
    zones: &[SampleZone],
) -> usize {
    let max_group = groups.iter().map(|g| g.output as usize).max().unwrap_or(0);
    let max_zone = zones.iter().map(|z| z.output as usize).max().unwrap_or(0);
    names
        .len()
        .max(max_group.max(max_zone) + 1)
        .clamp(1, MAX_SAMPLER_BUSES)
}

fn build_patch_from_zones(groups: &[SampleGroup], zones: &[SampleZone], sample_rate: f32) -> Patch {
    let mut zones_by_group: std::collections::HashMap<String, Vec<&SampleZone>> =
        std::collections::HashMap::new();
    for zone in zones {
        zones_by_group
            .entry(zone.group.clone())
            .or_default()
            .push(zone);
    }

    let mut dsp_groups = Vec::new();
    for group in groups {
        let group_name = group.name.clone();
        dsp_groups.push(Group {
            name: group_name,
            poly_limit: group.poly_limit,
            exclusive_group: group.exclusive_group,
            gain_db: group.gain_db,
            pan: group.pan,
            output: group.output,
            extra_sfz_opcodes: group.extra_sfz_opcodes.clone(),
            zones: zones_by_group
                .remove(&group.name)
                .unwrap_or_default()
                .into_iter()
                .map(|zone| build_dsp_zone(zone, sample_rate))
                .collect(),
            ..Default::default()
        });
    }

    for (group_name, group_zones) in zones_by_group {
        dsp_groups.push(Group {
            name: group_name,
            zones: group_zones
                .into_iter()
                .map(|zone| build_dsp_zone(zone, sample_rate))
                .collect(),
            ..Default::default()
        });
    }

    Patch {
        main_params: Vec::new(),
        parts: vec![Part {
            groups: dsp_groups,
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn apply_edited_zone_edits(patch: &mut Patch, edits: &HashMap<usize, SampleEditState>) {
    if edits.is_empty() {
        return;
    }
    for (index, edit_state) in edits {
        let mut zone_iter = patch
            .parts
            .iter_mut()
            .flat_map(|part| part.groups.iter_mut())
            .flat_map(|group| group.zones.iter_mut());
        if let Some(zone) = zone_iter.nth(*index) {
            zone.edit_state = edit_state.clone();
        }
    }
}

fn build_dsp_zone(zone: &SampleZone, sample_rate: f32) -> Zone {
    let mut variants = Vec::new();
    for file in &zone.files {
        if file
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("flac"))
        {
            match crate::common::audio_file::decode_file(file) {
                Ok(audio) => match audio.into_stereo() {
                    Ok(stereo) => {
                        let peak = stereo.peak;
                        let rms = stereo.rms;
                        let file_sample_rate = stereo.sample_rate;
                        let (data_l, data_r) = stereo.into_stereo_buffers();
                        let frames = data_l.len();
                        variants.push(Arc::new(Sample {
                            sample_rate: file_sample_rate,
                            data_l,
                            data_r,
                            frames,
                            peak,
                            rms,
                            loop_start: None,
                            loop_end: None,
                            cue_points: Vec::new(),
                        }));
                    }
                    Err(_) => variants.push(Arc::new(Sample::silent(sample_rate))),
                },
                Err(_) => variants.push(Arc::new(Sample::silent(sample_rate))),
            }
        }
    }

    let (sample, variants) = if variants.is_empty() {
        (Arc::new(Sample::silent(sample_rate)), Vec::new())
    } else {
        let sample = variants[0].clone();
        (sample, variants)
    };
    let mut dsp_zone = Zone::new_round_robin(
        zone.name.clone(),
        sample,
        zone.root_key,
        (zone.start_note as u8, zone.end_note as u8),
        (zone.vel_low, zone.vel_high),
        variants,
    );
    dsp_zone.key_fade_low = zone.key_fade_low;
    dsp_zone.key_fade_high = zone.key_fade_high;
    dsp_zone.vel_fade_low = zone.vel_fade_low;
    dsp_zone.vel_fade_high = zone.vel_fade_high;
    dsp_zone.key_fade_in = zone.key_fade_in;
    dsp_zone.key_fade_out = zone.key_fade_out;
    dsp_zone.vel_fade_in = zone.vel_fade_in;
    dsp_zone.vel_fade_out = zone.vel_fade_out;
    dsp_zone.pitch_offset = zone.pitch_offset;
    dsp_zone.key_tracking = zone.key_tracking;
    dsp_zone.velocity_curve = zone.velocity_curve;
    dsp_zone.key_tracking_curve = zone.key_tracking_curve;
    dsp_zone.gain_db = zone.gain_db;
    dsp_zone.pan = zone.pan;
    dsp_zone.output = zone.output;
    dsp_zone.width = zone.width;
    dsp_zone.position = zone.position;
    dsp_zone.amp_keytrack_db = zone.amp_keytrack_db;
    dsp_zone.reverse = zone.reverse;
    dsp_zone.play_mode = zone.play_mode;
    dsp_zone.loop_mode = zone.loop_mode;
    dsp_zone.loop_direction = zone.loop_direction;
    dsp_zone.loop_start = zone.loop_start;
    dsp_zone.loop_end = zone.loop_end;
    dsp_zone.loop_count = zone.loop_count;
    dsp_zone.loop_crossfade = zone.loop_crossfade;
    dsp_zone.start_offset = zone.start_offset;
    dsp_zone.offset_random = zone.offset_random;
    dsp_zone.end_offset = zone.end_offset;
    dsp_zone.delay = zone.delay;
    dsp_zone.delay_random = zone.delay_random;
    dsp_zone.pitch_bend_up = zone.pitch_bend_up;
    dsp_zone.pitch_bend_down = zone.pitch_bend_down;
    dsp_zone.variant_mode = zone.variant_mode;
    dsp_zone.channel_low = zone.channel_low;
    dsp_zone.channel_high = zone.channel_high;
    dsp_zone.pitch_bend_low = zone.pitch_bend_low;
    dsp_zone.pitch_bend_high = zone.pitch_bend_high;
    dsp_zone.cc_conditions = zone.cc_conditions.clone();
    dsp_zone.random_low = zone.random_low;
    dsp_zone.random_high = zone.random_high;
    dsp_zone.seq_length = zone.seq_length;
    dsp_zone.seq_position = zone.seq_position;
    dsp_zone.off_by = zone.off_by;
    dsp_zone.off_mode = zone.off_mode;
    dsp_zone.amp_veltrack = zone.amp_veltrack;
    dsp_zone.count = zone.count;
    dsp_zone.mod_matrix = zone.mod_matrix.clone();
    dsp_zone.extra_sfz_opcodes = zone.extra_sfz_opcodes.clone();
    dsp_zone.files = zone.files.clone();
    dsp_zone
}

struct AudioProcessor {
    engine: SamplerEngine,
    sample_rate: f32,
    group_outputs: Vec<(Vec<f32>, Vec<f32>)>,
    last_params_version: u64,
    last_zones_version: u64,
    last_patch_version: u64,
}

impl AudioProcessor {
    fn new(sample_rate: f64, max_frames: u32) -> Self {
        let sample_rate_f = sample_rate as f32;
        Self {
            engine: SamplerEngine::new(sample_rate_f, 32),
            sample_rate: sample_rate_f,
            group_outputs: vec![(
                vec![0.0; max_frames as usize],
                vec![0.0; max_frames as usize],
            )],
            last_params_version: 0,
            last_zones_version: 0,
            last_patch_version: 0,
        }
    }

    #[allow(dead_code)]
    fn reset(&mut self) {}

    fn apply_params(&mut self, shared: &SharedState) {
        self.engine
            .set_master_gain(shared.params.get(ParamId::MasterGain) as f32);
        self.engine.set_aeg_params(
            shared.params.get(ParamId::AmpAttack) as f32,
            shared.params.get(ParamId::AmpDecay) as f32,
            shared.params.get(ParamId::AmpSustain) as f32,
            shared.params.get(ParamId::AmpRelease) as f32,
        );
        self.engine.set_filter_params(filter_params(
            &shared.params,
            FilterParamIds {
                filter_type: ParamId::FilterType,
                subtype: ParamId::FilterSubtype,
                cutoff: ParamId::FilterCutoff,
                resonance: ParamId::FilterResonance,
                eg_amount: ParamId::FilterEgAmount,
                key_tracking: ParamId::FilterKeyTrack,
                drive: ParamId::FilterDrive,
                enabled: ParamId::FilterEnabled,
            },
        ));
        self.engine.set_filter2_params(filter_params(
            &shared.params,
            FilterParamIds {
                filter_type: ParamId::Filter2Type,
                subtype: ParamId::Filter2Subtype,
                cutoff: ParamId::Filter2Cutoff,
                resonance: ParamId::Filter2Resonance,
                eg_amount: ParamId::Filter2EgAmount,
                key_tracking: ParamId::Filter2KeyTrack,
                drive: ParamId::Filter2Drive,
                enabled: ParamId::Filter2Enabled,
            },
        ));
        self.engine
            .set_filter_eg_amount(shared.params.get(ParamId::FilterEgAmount) as f32);
        self.engine
            .set_filter2_eg_amount(shared.params.get(ParamId::Filter2EgAmount) as f32);
        self.engine.set_feg_params(
            shared.params.get(ParamId::FilterAttack) as f32,
            shared.params.get(ParamId::FilterDecay) as f32,
            shared.params.get(ParamId::FilterSustain) as f32,
            shared.params.get(ParamId::FilterRelease) as f32,
        );
        self.engine.set_eg2_params(
            shared.params.get(ParamId::Eg2Attack) as f32,
            shared.params.get(ParamId::Eg2Decay) as f32,
            shared.params.get(ParamId::Eg2Sustain) as f32,
            shared.params.get(ParamId::Eg2Release) as f32,
        );
        self.engine.set_eg3_params(
            shared.params.get(ParamId::Eg3Attack) as f32,
            shared.params.get(ParamId::Eg3Decay) as f32,
            shared.params.get(ParamId::Eg3Sustain) as f32,
            shared.params.get(ParamId::Eg3Release) as f32,
        );
        self.engine.set_eg4_params(
            shared.params.get(ParamId::Eg4Attack) as f32,
            shared.params.get(ParamId::Eg4Decay) as f32,
            shared.params.get(ParamId::Eg4Sustain) as f32,
            shared.params.get(ParamId::Eg4Release) as f32,
        );
        self.engine.set_eg5_params(
            shared.params.get(ParamId::Eg5Attack) as f32,
            shared.params.get(ParamId::Eg5Decay) as f32,
            shared.params.get(ParamId::Eg5Sustain) as f32,
            shared.params.get(ParamId::Eg5Release) as f32,
        );
        self.engine.set_lfo1_params(lfo_params(&shared.params, 0));
        self.engine.set_lfo2_params(lfo_params(&shared.params, 1));
        self.engine.set_lfo3_params(lfo_params(&shared.params, 2));
        self.engine.set_lfo4_params(lfo_params(&shared.params, 3));
        self.engine.set_lfo5_params(lfo_params(&shared.params, 4));
        self.engine.set_lfo6_params(lfo_params(&shared.params, 5));
        self.engine
            .set_global_mod_matrix(build_global_mod_matrix(&shared.params));
        self.engine.set_pitch_bend(0.0);
    }

    fn process(&mut self, shared: &SharedState, process: &mut Process) -> clap_process_status {
        let frames = process.frames_count() as usize;

        let mut changed_params: [Option<(ParamId, f64)>; 32] = [None; 32];
        let overflow = apply_param_events_sampler(
            shared,
            &process.in_events(),
            sanitize_param_value,
            &mut changed_params,
        );
        {
            let mut out_events = process.out_events();
            emit_pending_param_events_to_host_sampler(shared, &mut out_events);
        }

        let params_version = shared.params_version();
        if params_version != self.last_params_version {
            let any_changed = changed_params.iter().any(|x| x.is_some());
            let mut use_incremental = self.last_params_version != 0 && !overflow && any_changed;
            let mut dirty = DirtyFlags::default();

            if use_incremental {
                for &(id, value) in changed_params.iter().flatten() {
                    if !apply_param_id(self, id, value, &mut dirty) {
                        use_incremental = false;
                        break;
                    }
                }
            }

            if use_incremental {
                if dirty.master_gain {
                    self.engine
                        .set_master_gain(shared.params.get(ParamId::MasterGain) as f32);
                }
                // SamplerEngine has no master-pan setter yet, but mark the flag as observed.
                let _ = dirty.master_pan;
                if dirty.amp_eg {
                    self.engine.set_aeg_params(
                        shared.params.get(ParamId::AmpAttack) as f32,
                        shared.params.get(ParamId::AmpDecay) as f32,
                        shared.params.get(ParamId::AmpSustain) as f32,
                        shared.params.get(ParamId::AmpRelease) as f32,
                    );
                }
                if dirty.filter {
                    let filter = filter_params(
                        &shared.params,
                        FilterParamIds {
                            filter_type: ParamId::FilterType,
                            subtype: ParamId::FilterSubtype,
                            cutoff: ParamId::FilterCutoff,
                            resonance: ParamId::FilterResonance,
                            eg_amount: ParamId::FilterEgAmount,
                            key_tracking: ParamId::FilterKeyTrack,
                            drive: ParamId::FilterDrive,
                            enabled: ParamId::FilterEnabled,
                        },
                    );
                    self.engine.set_filter_params(filter);
                }
                if dirty.filter2 {
                    let filter = filter_params(
                        &shared.params,
                        FilterParamIds {
                            filter_type: ParamId::Filter2Type,
                            subtype: ParamId::Filter2Subtype,
                            cutoff: ParamId::Filter2Cutoff,
                            resonance: ParamId::Filter2Resonance,
                            eg_amount: ParamId::Filter2EgAmount,
                            key_tracking: ParamId::Filter2KeyTrack,
                            drive: ParamId::Filter2Drive,
                            enabled: ParamId::Filter2Enabled,
                        },
                    );
                    self.engine.set_filter2_params(filter);
                }
                if dirty.filter_eg {
                    self.engine
                        .set_filter_eg_amount(shared.params.get(ParamId::FilterEgAmount) as f32);
                }
                if dirty.filter2_eg {
                    self.engine
                        .set_filter2_eg_amount(shared.params.get(ParamId::Filter2EgAmount) as f32);
                }
                if dirty.feg {
                    self.engine.set_feg_params(
                        shared.params.get(ParamId::FilterAttack) as f32,
                        shared.params.get(ParamId::FilterDecay) as f32,
                        shared.params.get(ParamId::FilterSustain) as f32,
                        shared.params.get(ParamId::FilterRelease) as f32,
                    );
                }
                if dirty.eg2 {
                    self.engine.set_eg2_params(
                        shared.params.get(ParamId::Eg2Attack) as f32,
                        shared.params.get(ParamId::Eg2Decay) as f32,
                        shared.params.get(ParamId::Eg2Sustain) as f32,
                        shared.params.get(ParamId::Eg2Release) as f32,
                    );
                }
                if dirty.eg3 {
                    self.engine.set_eg3_params(
                        shared.params.get(ParamId::Eg3Attack) as f32,
                        shared.params.get(ParamId::Eg3Decay) as f32,
                        shared.params.get(ParamId::Eg3Sustain) as f32,
                        shared.params.get(ParamId::Eg3Release) as f32,
                    );
                }
                if dirty.eg4 {
                    self.engine.set_eg4_params(
                        shared.params.get(ParamId::Eg4Attack) as f32,
                        shared.params.get(ParamId::Eg4Decay) as f32,
                        shared.params.get(ParamId::Eg4Sustain) as f32,
                        shared.params.get(ParamId::Eg4Release) as f32,
                    );
                }
                if dirty.eg5 {
                    self.engine.set_eg5_params(
                        shared.params.get(ParamId::Eg5Attack) as f32,
                        shared.params.get(ParamId::Eg5Decay) as f32,
                        shared.params.get(ParamId::Eg5Sustain) as f32,
                        shared.params.get(ParamId::Eg5Release) as f32,
                    );
                }
                if dirty.lfo1 {
                    self.engine.set_lfo1_params(lfo_params(&shared.params, 0));
                }
                if dirty.lfo2 {
                    self.engine.set_lfo2_params(lfo_params(&shared.params, 1));
                }
                if dirty.lfo3 {
                    self.engine.set_lfo3_params(lfo_params(&shared.params, 2));
                }
                if dirty.lfo4 {
                    self.engine.set_lfo4_params(lfo_params(&shared.params, 3));
                }
                if dirty.lfo5 {
                    self.engine.set_lfo5_params(lfo_params(&shared.params, 4));
                }
                if dirty.lfo6 {
                    self.engine.set_lfo6_params(lfo_params(&shared.params, 5));
                }
                if dirty.modulations {
                    self.engine
                        .set_global_mod_matrix(build_global_mod_matrix(&shared.params));
                }
            } else {
                self.apply_params(shared);
            }
            self.last_params_version = params_version;
        }

        let zones_version = shared.zones_version();
        if zones_version != self.last_zones_version {
            let zones = shared.zones.load();
            let groups = shared.groups.load();
            let mut patch = build_patch_from_zones(&groups, &zones, self.sample_rate);
            let edited_zone_edits = shared.edited_zone_edits.lock().clone();
            apply_edited_zone_edits(&mut patch, &edited_zone_edits);
            self.engine.set_patch(patch);
            self.last_zones_version = zones_version;
        }

        let patch_version = shared.patch_version();
        if patch_version != self.last_patch_version {
            let mut patch = (*shared.patch.load()).clone();
            let edited_zone_edits = shared.edited_zone_edits.lock().clone();
            apply_edited_zone_edits(&mut patch, &edited_zone_edits);
            self.engine.set_patch(patch);
            self.last_patch_version = patch_version;
        }

        if let Some(note) = shared.drain_pending_note_off() {
            self.engine.note_off(note, 0);
        }
        if let Some((note, velocity)) = shared.drain_pending_note_on() {
            self.engine.note_on(note, velocity, 0);
        }

        let events = process.in_events();
        for i in 0..events.size() {
            let header = unsafe { events.get_unchecked(i) };
            if header.space_id() != CLAP_CORE_EVENT_SPACE_ID {
                continue;
            }
            match header.r#type() {
                t if t == CLAP_EVENT_NOTE_ON as u16 => {
                    if let Ok(note) = header.note() {
                        self.engine.note_on(
                            note.key() as u8,
                            note.velocity() as u8,
                            note.channel() as u8,
                        );
                    }
                }
                t if t == CLAP_EVENT_NOTE_OFF as u16 => {
                    if let Ok(note) = header.note() {
                        self.engine.note_off(note.key() as u8, note.channel() as u8);
                    }
                }
                t if t == CLAP_EVENT_NOTE_EXPRESSION as u16 => {
                    if let Ok(expr) = header.note_expression() {
                        let key = expr.key() as u8;
                        let value = expr.value() as f32;
                        let expr_id = expr.expression_id() as u32;
                        if expr_id == CLAP_NOTE_EXPRESSION_PRESSURE as u32 {
                            self.engine.set_note_pressure(key, value);
                        } else if expr_id == CLAP_NOTE_EXPRESSION_TUNING as u32 {
                            self.engine.set_note_tuning(key, value * 100.0);
                        } else if expr_id == CLAP_NOTE_EXPRESSION_BRIGHTNESS as u32 {
                        } else if expr_id == CLAP_NOTE_EXPRESSION_VOLUME as u32 {
                            self.engine.set_note_volume(key, value);
                        } else if expr_id == CLAP_NOTE_EXPRESSION_PAN as u32 {
                        }
                    }
                }
                t if t == CLAP_EVENT_MIDI as u16 => {
                    if let Ok(midi) = header.midi() {
                        let data = midi.data();
                        match data[0] & 0xF0 {
                            0x90 => {
                                let channel = data[0] & 0x0F;
                                if data[2] > 0 {
                                    self.engine.note_on(data[1], data[2], channel);
                                } else {
                                    self.engine.note_off(data[1], channel);
                                }
                            }
                            0x80 => {
                                let channel = data[0] & 0x0F;
                                self.engine.note_off(data[1], channel);
                            }
                            0xB0 => {
                                let controller = data[1];
                                let value = data[2];
                                let normalized = value as f32 / 127.0;
                                match controller {
                                    1 => self.engine.set_mod_wheel(normalized),
                                    7 => self.engine.set_channel_volume(normalized),
                                    11 => self.engine.set_expression(normalized),
                                    64 => self.engine.set_sustain_pedal(value >= 64),
                                    120 => self.engine.all_sound_off(),
                                    123 => self.engine.all_notes_off(),
                                    _ => {}
                                }
                            }
                            0xE0 => {
                                let bend_value = ((data[2] as i16) << 7 | (data[1] as i16)) - 8192;
                                let normalized = bend_value as f32 / 8192.0;
                                self.engine.set_pitch_bend(normalized);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        let group_output_count = process.audio_outputs_count().div_ceil(2).max(1) as usize;
        if self.group_outputs.len() < group_output_count {
            self.group_outputs.resize_with(group_output_count, || {
                (vec![0.0; frames], vec![0.0; frames])
            });
        }
        for (out_l, out_r) in &mut self.group_outputs[..group_output_count] {
            if out_l.len() < frames {
                out_l.resize(frames, 0.0);
            }
            if out_r.len() < frames {
                out_r.resize(frames, 0.0);
            }
        }
        self.engine
            .process_group_outputs(&mut self.group_outputs[..group_output_count], frames);
        if let Some((out_l, out_r)) = self.group_outputs.first() {
            shared.set_output_levels_db(peak_db(&out_l[..frames]), peak_db(&out_r[..frames]));
        } else {
            shared.set_output_levels_db(-90.0, -90.0);
        }

        for port_index in 0..process.audio_outputs_count() {
            let mut out_port = process.audio_outputs(port_index);
            let ch_count = out_port.channel_count() as usize;
            if ch_count == 0 {
                continue;
            }
            for channel in 0..ch_count {
                let dst = unsafe {
                    std::slice::from_raw_parts_mut(
                        out_port.data32(channel as u32).as_mut_ptr(),
                        frames,
                    )
                };
                let bus_index = (port_index / 2) as usize;
                let is_left = port_index.is_multiple_of(2);
                match (self.group_outputs.get(bus_index), channel) {
                    (Some((out_l, _)), 0) if is_left => dst.copy_from_slice(&out_l[..frames]),
                    (Some((_, out_r)), 0) => dst.copy_from_slice(&out_r[..frames]),
                    _ => dst.fill(0.0),
                }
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

    fn on_instance_drop(&self) {
        // The loader thread executes code from this shared library. Make sure
        // it has finished before the rest of the plugin state is torn down,
        // otherwise dlclose can unmap the library while the thread is still
        // running and crash the dynamic linker.
        self.wait_for_load_thread();
    }
}

impl crate::common::clap_harness::Processor<SharedState> for AudioProcessor {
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

unsafe extern "C-unwind" fn ext_audio_ports_count(
    plugin: *const clap_plugin,
    is_input: bool,
) -> u32 {
    if is_input {
        return 0;
    }
    let inst = unsafe { instance(plugin) };
    let names = inst.shared.output_names.load();
    let groups = inst.shared.groups.load();
    let zones = inst.shared.zones.load();
    (required_output_bus_count(&names, &groups, &zones) * 2) as u32
}

unsafe extern "C-unwind" fn ext_audio_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    unsafe {
        if is_input || info.is_null() {
            return false;
        }
        let inst = instance(plugin);
        let names = inst.shared.output_names.load();
        let groups = inst.shared.groups.load();
        let zones = inst.shared.zones.load();
        let bus_index = (index / 2) as usize;
        let bus_count = required_output_bus_count(&names, &groups, &zones);
        if bus_index >= bus_count {
            return false;
        }
        let output_name = output_bus_label(&names, bus_index);
        let info = &mut *info;
        info.id = index;
        info.channel_count = 1;
        let side = if index.is_multiple_of(2) { "L" } else { "R" };
        copy_str_to_array(&format!("{output_name} {side}"), &mut info.name);
        info.flags = if bus_index == 0 {
            CLAP_AUDIO_PORT_IS_MAIN
        } else {
            0
        };
        info.port_type = CLAP_PORT_MONO.as_ptr();
        info.in_place_pair = CLAP_INVALID_ID;
        true
    }
}

static EXT_AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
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
    unsafe {
        if !is_input || index != 0 {
            return false;
        }
        let info = &mut *info;
        info.id = 0;
        info.supported_dialects = CLAP_NOTE_DIALECT_MIDI;
        info.preferred_dialect = CLAP_NOTE_DIALECT_MIDI;
        copy_str_to_array("Midi In", &mut info.name);
        true
    }
}

static EXT_NOTE_PORTS: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(ext_note_ports_count),
    get: Some(ext_note_ports_get),
};

fn build_note_names(zones: &[SampleZone]) -> Vec<(u8, String)> {
    let mut names: Vec<(u8, String)> = Vec::new();
    for zone in zones {
        let name = if zone.group.is_empty() {
            zone.name.clone()
        } else {
            zone.group.clone()
        };
        if name.is_empty() {
            continue;
        }
        let start = zone.start_note.min(zone.end_note).min(127);
        let end = zone.start_note.max(zone.end_note).min(127);
        for note in start..=end {
            let note = note as u8;
            if let Some(existing) = names.iter_mut().find(|(n, _)| *n == note) {
                if !existing.1.split('/').any(|part| part.trim() == name) {
                    existing.1.push_str(" / ");
                    existing.1.push_str(&name);
                }
            } else {
                names.push((note, name.clone()));
            }
        }
    }
    names.sort_by_key(|(note, _)| *note);
    names
}

unsafe extern "C-unwind" fn ext_note_name_count(plugin: *const clap_plugin) -> u32 {
    unsafe {
        if plugin.is_null() {
            return 0;
        }
        let inst = instance(plugin);
        build_note_names(&inst.shared.zones.load()).len() as u32
    }
}

unsafe extern "C-unwind" fn ext_note_name_get(
    plugin: *const clap_plugin,
    index: u32,
    note_name: *mut clap_note_name,
) -> bool {
    unsafe {
        if plugin.is_null() || note_name.is_null() {
            return false;
        }
        let inst = instance(plugin);
        let names = build_note_names(&inst.shared.zones.load());
        let Some((note, name)) = names.get(index as usize) else {
            return false;
        };
        let out = &mut *note_name;
        out.name.fill(0);
        let bytes = name.as_bytes();
        let len = bytes.len().min(out.name.len().saturating_sub(1));
        for (i, &b) in bytes.iter().enumerate().take(len) {
            out.name[i] = b as c_char;
        }
        out.key = *note as i16;
        out.channel = -1;
        true
    }
}

static EXT_NOTE_NAME: clap_plugin_note_name = clap_plugin_note_name {
    count: Some(ext_note_name_count),
    get: Some(ext_note_name_get),
};

unsafe extern "C-unwind" fn ext_params_count(_plugin: *const clap_plugin) -> u32 {
    ParamId::COUNT as u32
}

unsafe extern "C-unwind" fn ext_params_get_info(
    _plugin: *const clap_plugin,
    param_index: u32,
    info: *mut maolan_clap::ffi::clap_param_info,
) -> bool {
    unsafe {
        let index = param_index as usize;
        if index >= ParamId::COUNT {
            return false;
        }
        let def = &PARAMS[index];
        let info = &mut *info;
        info.id = index as clap_id;
        copy_str_to_array(def.name, &mut info.name);
        copy_str_to_array(def.module, &mut info.module);
        info.min_value = def.min;
        info.max_value = def.max;
        info.default_value = def.default;
        info.flags = def.flags;
        true
    }
}

unsafe extern "C-unwind" fn ext_params_get_value(
    plugin: *const clap_plugin,
    param_id: clap_id,
    out_value: *mut f64,
) -> bool {
    unsafe {
        let inst = instance(plugin);
        let Some(id) = ParamId::from_raw(param_id) else {
            return false;
        };
        *out_value = inst.shared.params.get(id);
        true
    }
}

unsafe extern "C-unwind" fn ext_params_value_to_text(
    _plugin: *const clap_plugin,
    _param_id: clap_id,
    value: f64,
    out_buffer: *mut c_char,
    out_capacity: u32,
) -> bool {
    let text = format!("{:.3}", value);
    let buf =
        unsafe { std::slice::from_raw_parts_mut(out_buffer as *mut u8, out_capacity as usize) };
    let bytes = text.as_bytes();
    let len = bytes.len().min(buf.len().saturating_sub(1));
    buf[..len].copy_from_slice(&bytes[..len]);
    if len < buf.len() {
        buf[len] = 0;
    }
    true
}

unsafe extern "C-unwind" fn ext_params_text_to_value(
    _plugin: *const clap_plugin,
    param_id: clap_id,
    text: *const c_char,
    out_value: *mut f64,
) -> bool {
    unsafe {
        let Some(id) = ParamId::from_raw(param_id) else {
            return false;
        };
        let text = match CStr::from_ptr(text).to_str() {
            Ok(t) => t,
            Err(_) => return false,
        };
        let value = match text.parse::<f64>() {
            Ok(v) => v,
            Err(_) => return false,
        };
        *out_value = sanitize_param_value(id, value);
        true
    }
}

unsafe extern "C-unwind" fn ext_params_flush(
    plugin: *const clap_plugin,
    in_events: *const maolan_clap::ffi::clap_input_events,
    out_events: *const maolan_clap::ffi::clap_output_events,
) {
    unsafe {
        let inst = instance(plugin);
        if !in_events.is_null() {
            let input = InputEvents::new_unchecked(&*in_events);
            let mut changed: [Option<(ParamId, f64)>; 32] = [None; 32];
            apply_param_events_sampler(&inst.shared, &input, sanitize_param_value, &mut changed);
        }
        if !out_events.is_null() {
            let mut output = OutputEvents::new_unchecked(&*out_events);
            emit_pending_param_events_to_host_sampler(&inst.shared, &mut output);
        }
    }
}

/// Expand a leading `~` in a path to the user's home directory.
fn expand_tilde(path: std::path::PathBuf) -> std::path::PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    path
}

static EXT_PARAMS: clap_plugin_params = clap_plugin_params {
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
    unsafe {
        if plugin.is_null() || stream.is_null() {
            return false;
        }
        let inst = instance(plugin);
        let state = inst.shared.snapshot_state();
        let bytes = match state.to_bytes() {
            Ok(bytes) => bytes,
            Err(_e) => {
                return false;
            }
        };
        let mut ostream = OStream::new_unchecked(stream);
        ostream.write_all(&bytes).is_ok()
    }
}

unsafe extern "C-unwind" fn ext_state_load(
    plugin: *const clap_plugin,
    stream: *const clap_istream,
) -> bool {
    unsafe {
        if plugin.is_null() || stream.is_null() {
            return false;
        }
        let inst = instance(plugin);
        let mut istream = IStream::new_unchecked(stream);
        let mut bytes = Vec::new();
        if istream.read_to_end(&mut bytes).is_err() {
            return false;
        }
        let state = match PluginState::from_bytes(&bytes) {
            Ok(state) => state,
            Err(_e) => {
                return false;
            }
        };
        inst.shared.restore_saved_state(state);
        true
    }
}

static EXT_STATE: clap_plugin_state = clap_plugin_state {
    save: Some(ext_state_save),
    load: Some(ext_state_load),
};

/// Bundle base name for the `clap.resource-directory/1` collect handler: the
/// sanitized stem of the loaded instrument file (mirroring the GUI export
/// dialog's default name), suffixed with the unique instance id so concurrent
/// plugin instances never overwrite each other's bundles in the shared
/// resource directory.
fn collect_bundle_name(instrument_path: &std::path::Path, instance_id: u64) -> String {
    let base = instrument_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .map(sanitize_export_name)
        .unwrap_or_else(|| String::from("sampler"));
    format!("{base}-{instance_id}")
}

/// Builds the ordered list of bundle file paths relative to the resource
/// directory: the SFZ itself first, then the (sorted) sample WAVs of its
/// `<stem>_samples/` directory.
fn bundle_file_list(sfz_name: &str, sample_names: &mut Vec<String>) -> Vec<String> {
    sample_names.sort();
    let stem = sfz_name.strip_suffix(".sfz").unwrap_or(sfz_name);
    let mut files = vec![sfz_name.to_string()];
    for name in sample_names {
        files.push(format!("{stem}_samples/{name}"));
    }
    files
}

/// Returns the paths of the current instrument bundle relative to the shared
/// resource directory: the SFZ plus the entries of its `<stem>_samples/`
/// directory, in a deterministic order. Empty when no bundle lives inside the
/// resource directory.
fn resource_files(shared: &SharedState) -> Vec<String> {
    let Some(dir) = shared.resource_dir.read().clone() else {
        return Vec::new();
    };
    let dir = std::path::Path::new(&dir);
    let Some(instrument_path) = shared.instrument_path.lock().clone() else {
        return Vec::new();
    };
    if !resource_file_in_dir(dir, &instrument_path) {
        return Vec::new();
    }
    let Some(sfz_name) = instrument_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
    else {
        return Vec::new();
    };
    let stem = sfz_name.strip_suffix(".sfz").unwrap_or(&sfz_name);
    let samples_dir = instrument_path.with_file_name(format!("{stem}_samples"));
    let mut sample_names = match std::fs::read_dir(&samples_dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect(),
        Err(_) => Vec::new(),
    };
    bundle_file_list(&sfz_name, &mut sample_names)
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
    tracing::info!(?dir, is_shared, "Sampler resource_directory set_directory");
    *inst.shared.resource_dir.write() = dir;
}

unsafe extern "C-unwind" fn ext_resource_directory_collect(plugin: *const clap_plugin, all: bool) {
    if plugin.is_null() {
        return;
    }
    let inst = unsafe { instance(plugin) };
    let shared = &inst.shared;
    let Some(dir) = shared.resource_dir.read().clone() else {
        tracing::info!("Sampler resource_directory collect: no resource directory set");
        return;
    };
    let dir = std::path::Path::new(&dir);
    let Some(instrument_path) = shared.instrument_path.lock().clone() else {
        tracing::info!("Sampler resource_directory collect: no instrument loaded");
        return;
    };
    if shared
        .patch
        .load()
        .parts
        .iter()
        .all(|part| part.groups.iter().all(|group| group.zones.is_empty()))
    {
        tracing::info!("Sampler resource_directory collect: current patch has no zones");
        return;
    }

    let bundle_name = collect_bundle_name(&instrument_path, shared.instance_id);
    let bundle_path = dir.join(format!("{bundle_name}.sfz"));
    let patch = build_export_patch(shared);

    // The samples directory carries this instance's own id in its name, so it
    // can only be a previous export of this very instance. Remove it to keep
    // stale WAVs from accumulating when the patch shrinks between collects.
    let samples_dir = dir.join(format!("{bundle_name}_samples"));
    if samples_dir.is_dir()
        && let Err(err) = std::fs::remove_dir_all(&samples_dir)
    {
        tracing::warn!(
            ?samples_dir,
            %err,
            "Sampler resource_directory collect: failed to clear previous samples directory"
        );
        return;
    }

    if let Err(err) = export_patch_to_sfz(&bundle_path, &patch) {
        tracing::warn!(
            ?bundle_path,
            %err,
            "Sampler resource_directory collect: export failed"
        );
        return;
    }
    tracing::info!(
        ?bundle_path,
        all,
        "Sampler resource_directory collect: exported bundle"
    );
    Arc::clone(shared).restore_file_with_preset(bundle_path, None);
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
    crate::sampler::gui::is_api_supported(api, is_floating)
}

unsafe extern "C-unwind" fn ext_gui_get_preferred_api(
    _plugin: *const clap_plugin,
    api: *mut *const c_char,
    is_floating: *mut bool,
) -> bool {
    if api.is_null() || is_floating.is_null() {
        return false;
    }
    unsafe {
        *api = crate::sampler::gui::preferred_api().as_ptr();
        *is_floating = false;
    }
    true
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
    _plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    if width.is_null() || height.is_null() {
        return false;
    }
    unsafe {
        *width = crate::sampler::gui::EDITOR_WIDTH;
        *height = crate::sampler::gui::EDITOR_HEIGHT;
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_can_resize(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C-unwind" fn ext_gui_get_resize_hints(
    _plugin: *const clap_plugin,
    hints: *mut maolan_clap::ffi::clap_gui_resize_hints,
) -> bool {
    if hints.is_null() {
        return false;
    }
    unsafe {
        (*hints).can_resize_horizontally = true;
        (*hints).can_resize_vertically = true;
        (*hints).preserve_aspect_ratio = false;
        (*hints).aspect_ratio_width = crate::sampler::gui::EDITOR_WIDTH;
        (*hints).aspect_ratio_height = crate::sampler::gui::EDITOR_HEIGHT;
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_adjust_size(
    _plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    if width.is_null() || height.is_null() {
        return false;
    }
    unsafe {
        *width = (*width).max(760);
        *height = (*height).max(520);
    }
    true
}

unsafe extern "C-unwind" fn ext_gui_set_size(
    _plugin: *const clap_plugin,
    _width: u32,
    _height: u32,
) -> bool {
    true
}

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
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

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if api == CLAP_WINDOW_API_X11 {
        let parent = crate::sampler::gui::ParentWindowHandle::X11(unsafe {
            window.clap_window__.x11 as usize
        });
        return inst
            .gui_bridge
            .lock()
            .set_parent(inst.shared.clone(), parent);
    }

    #[cfg(target_os = "windows")]
    if api == CLAP_WINDOW_API_WIN32 {
        let parent =
            crate::sampler::gui::ParentWindowHandle::Win32(unsafe { window.clap_window__.win32 });
        return inst
            .gui_bridge
            .lock()
            .set_parent(inst.shared.clone(), parent);
    }

    #[cfg(target_os = "macos")]
    if api == CLAP_WINDOW_API_COCOA {
        let parent =
            crate::sampler::gui::ParentWindowHandle::Cocoa(unsafe { window.clap_window__.cocoa });
        return inst
            .gui_bridge
            .lock()
            .set_parent(inst.shared.clone(), parent);
    }

    false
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
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        &EXT_AUDIO_PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_NOTE_PORTS {
        &EXT_NOTE_PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_NOTE_NAME {
        &EXT_NOTE_NAME as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &EXT_PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_STATE {
        &EXT_STATE as *const _ as *const c_void
    } else if id == CLAP_EXT_RESOURCE_DIRECTORY {
        &RESOURCE_DIRECTORY_EXT as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI {
        &GUI_EXT as *const _ as *const c_void
    } else {
        null()
    }
}

/// # Safety
///
/// The returned pointer is valid for the lifetime of the program and points to
/// a static CLAP plugin descriptor.
pub unsafe fn clap_descriptor_ptr() -> *const clap_plugin_descriptor {
    &DESCRIPTOR.0
}

/// # Safety
///
/// `host` and `plugin_id` must be valid pointers suitable for the CLAP plugin
/// factory `create_plugin` callback. The returned plugin pointer must be handled
/// according to the CLAP lifetime rules.
pub unsafe fn clap_create_plugin(
    host: *const clap_host,
    plugin_id: *const c_char,
) -> *const clap_plugin {
    unsafe {
        if host.is_null() || plugin_id.is_null() {
            return null();
        }
        let id = CStr::from_ptr(plugin_id);
        if id != CStr::from_ptr(PLUGIN_ID.as_ptr().cast()) {
            return null();
        }
        let instance = Box::new(Instance::new_with_shared(
            host,
            PORTS,
            Arc::new(SharedState::default()),
        ));
        let plugin = Box::new(clap_plugin {
            desc: clap_descriptor_ptr(),
            plugin_data: Box::into_raw(instance).cast(),
            init: Some(
                crate::common::clap_harness::plugin_init::<
                    SharedState,
                    AudioProcessor,
                    GuiBridge,
                    (),
                >,
            ),
            destroy: Some(
                crate::common::clap_harness::plugin_destroy::<
                    SharedState,
                    AudioProcessor,
                    GuiBridge,
                    (),
                >,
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
            reset: None,
            process: Some(
                crate::common::clap_harness::plugin_process::<
                    SharedState,
                    AudioProcessor,
                    GuiBridge,
                    (),
                >,
            ),
            get_extension: Some(plugin_get_extension),
            on_main_thread: None,
        });
        Box::into_raw(plugin)
    }
}

const PORTS: crate::common::clap_harness::PortConfig = crate::common::clap_harness::PortConfig {
    inputs: crate::common::clap_harness::PortDesc {
        count: 0,
        channel_count: 1,
        port_type: crate::common::clap_harness::CLAP_PORT_MONO_REF,
        names: &[],
    },
    outputs: crate::common::clap_harness::PortDesc {
        count: 1,
        channel_count: 2,
        port_type: crate::common::clap_harness::CLAP_PORT_STEREO_REF,
        names: &["Stereo Out"],
    },
};

impl crate::common::clap_harness::GuiHooks<SharedState> for GuiBridge {
    type Parent = crate::sampler::gui::ParentWindowHandle;

    fn is_api_supported(api: &CStr, is_floating: bool) -> bool {
        crate::sampler::gui::is_api_supported(api, is_floating)
    }

    fn preferred_api() -> &'static CStr {
        crate::sampler::gui::preferred_api()
    }

    fn editor_size() -> (u32, u32) {
        (
            crate::sampler::gui::EDITOR_WIDTH,
            crate::sampler::gui::EDITOR_HEIGHT,
        )
    }

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    ))]
    fn parent_from_window(window: &clap_window, api: &CStr) -> Option<Self::Parent> {
        use maolan_clap::ffi::{CLAP_WINDOW_API_COCOA, CLAP_WINDOW_API_WIN32, CLAP_WINDOW_API_X11};
        if api == CLAP_WINDOW_API_X11 {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            {
                Some(crate::sampler::gui::ParentWindowHandle::X11(unsafe {
                    window.clap_window__.x11 as usize
                }))
            }
            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            {
                None
            }
        } else if api == CLAP_WINDOW_API_WIN32 {
            #[cfg(target_os = "windows")]
            {
                Some(crate::sampler::gui::ParentWindowHandle::Win32(unsafe {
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
                Some(crate::sampler::gui::ParentWindowHandle::Cocoa(unsafe {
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
        target_os = "freebsd"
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
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn sampler_apply_param_id_handles_all_param_ids() {
        let mut processor = AudioProcessor::new(48_000.0, 128);
        for id in ParamId::all() {
            let mut dirty = DirtyFlags::default();
            assert!(
                apply_param_id(&mut processor, id, 0.0, &mut dirty),
                "apply_param_id returned false for {id:?}"
            );
        }
    }

    #[test]
    fn build_zones_from_patch_maps_dsp_zones_to_sample_zones() {
        let mut hard = Zone::new_round_robin(
            String::from("Kick Hard"),
            Arc::new(Sample::silent(48_000.0)),
            36,
            (36, 42),
            (100, 127),
            Vec::new(),
        );
        hard.files = vec![PathBuf::from("kick_hard.wav")];
        let patch = Patch {
            parts: vec![Part {
                groups: vec![Group {
                    name: String::from("Kick"),
                    zones: vec![
                        hard,
                        Zone::new_round_robin(
                            String::from("Kick Soft"),
                            Arc::new(Sample::silent(48_000.0)),
                            36,
                            (36, 42),
                            (0, 99),
                            Vec::new(),
                        ),
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let zones = build_zones_from_patch(&patch);
        assert_eq!(zones.len(), 2);
        assert_eq!(zones[0].name, "Kick Hard");
        assert_eq!(zones[0].start_note, 36);
        assert_eq!(zones[0].end_note, 42);
        assert_eq!(zones[0].vel_low, 100);
        assert_eq!(zones[0].vel_high, 127);
        assert_eq!(zones[0].group, "Kick");
        assert_eq!(zones[0].files, vec![PathBuf::from("kick_hard.wav")]);
        assert!(zones[1].files.is_empty());
        assert_eq!(zones[1].name, "Kick Soft");
        assert_eq!(zones[1].vel_low, 0);
        assert_eq!(zones[1].vel_high, 99);
    }

    #[test]
    fn build_groups_from_patch_preserves_group_processors_and_keyswitches() {
        use crate::common::envelope::AdsrParams;
        use crate::common::filter::FilterParams;
        use crate::sampler::dsp::voice::LfoParams;

        let mut group = Group {
            name: String::from("Drums"),
            ..Default::default()
        };
        group.output = 3;
        group.sw_last = Some(60);
        group.sw_default = Some(48);
        group.sw_label = Some(String::from("Kit A"));
        group.eg1_params = Some(AdsrParams {
            attack: 0.05,
            ..Default::default()
        });
        group.eg2_params = Some(AdsrParams {
            decay: 0.2,
            ..Default::default()
        });
        group.lfo1_params = Some(LfoParams {
            rate: 2.0,
            ..Default::default()
        });
        group.filter_params = Some(FilterParams {
            cutoff: 1000.0,
            ..Default::default()
        });

        let patch = Patch {
            parts: vec![Part {
                groups: vec![group],
                ..Default::default()
            }],
            ..Default::default()
        };

        let groups = build_groups_from_patch(&patch);
        assert_eq!(groups.len(), 1);
        let sample_group = &groups[0];
        assert_eq!(sample_group.output, 3);
        assert_eq!(sample_group.sw_last, Some(60));
        assert_eq!(sample_group.sw_default, Some(48));
        assert_eq!(sample_group.sw_label.as_deref(), Some("Kit A"));
        assert_eq!(sample_group.eg1_params.map(|p| p.attack), Some(0.05));
        assert_eq!(sample_group.eg2_params.map(|p| p.decay), Some(0.2));
        assert_eq!(sample_group.lfo1_params.map(|p| p.rate), Some(2.0));
        assert_eq!(sample_group.filter_params.map(|p| p.cutoff), Some(1000.0));
    }

    #[test]
    fn build_note_names_publishes_group_names_per_note() {
        let zones = vec![
            SampleZone::new_basic(
                String::from("Kick sample"),
                Vec::new(),
                36,
                36,
                0,
                127,
                String::from("Kick"),
            ),
            SampleZone::new_basic(
                String::from("Snare sample"),
                Vec::new(),
                38,
                38,
                0,
                127,
                String::from("Snare"),
            ),
            SampleZone::new_basic(
                String::new(),
                Vec::new(),
                42,
                42,
                0,
                127,
                String::from("Hats"),
            ),
        ];
        let names = build_note_names(&zones);
        assert_eq!(names.len(), 3);
        assert!(names.contains(&(36, "Kick".to_string())));
        assert!(names.contains(&(38, "Snare".to_string())));
        assert!(names.contains(&(42, "Hats".to_string())));
    }

    #[test]
    fn collect_bundle_name_sanitizes_stem_and_appends_instance_id() {
        assert_eq!(
            collect_bundle_name(std::path::Path::new("/kits/A/Piano.sfz"), 3),
            "Piano-3"
        );
        assert_eq!(
            collect_bundle_name(std::path::Path::new("/kits/My Grand!.sfz"), 12),
            "My_Grand-12"
        );
    }

    #[test]
    fn collect_bundle_name_falls_back_to_sampler_without_stem() {
        assert_eq!(
            collect_bundle_name(std::path::Path::new("/"), 1),
            "sampler-1"
        );
        assert_eq!(
            collect_bundle_name(std::path::Path::new("/kits/no_extension"), 2),
            "no_extension-2"
        );
    }

    #[test]
    fn bundle_file_list_places_sfz_first_and_sorts_samples() {
        let mut samples = vec![
            String::from("003_b.wav"),
            String::from("001_a.wav"),
            String::from("002_c.wav"),
        ];
        assert_eq!(
            bundle_file_list("Piano-3.sfz", &mut samples),
            vec![
                String::from("Piano-3.sfz"),
                String::from("Piano-3_samples/001_a.wav"),
                String::from("Piano-3_samples/002_c.wav"),
                String::from("Piano-3_samples/003_b.wav"),
            ]
        );
    }

    #[test]
    fn resource_files_is_empty_when_instrument_lives_outside_resource_dir() {
        let shared = SharedState::default();
        *shared.resource_dir.write() = Some(String::from("/session/data"));
        *shared.instrument_path.lock() = Some(std::path::PathBuf::from("/kits/Piano.sfz"));
        assert!(resource_files(&shared).is_empty());

        let shared = SharedState::default();
        *shared.instrument_path.lock() = Some(std::path::PathBuf::from("/session/data/Piano.sfz"));
        assert!(resource_files(&shared).is_empty());
    }

    #[test]
    fn resource_files_enumerates_exported_bundle_relative_to_resource_dir() {
        let dir =
            std::env::temp_dir().join(format!("maolan_sampler_bundle_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut zone = Zone::new_round_robin(
            String::from("kick"),
            Arc::new(Sample::silent(48_000.0)),
            36,
            (36, 36),
            (0, 127),
            Vec::new(),
        );
        zone.files = vec![std::path::PathBuf::from("kick.wav")];
        let mut group = Group {
            name: String::from("Drums"),
            ..Default::default()
        };
        group.zones.push(zone);
        let patch = Patch {
            parts: vec![Part {
                groups: vec![group],
                ..Default::default()
            }],
            ..Default::default()
        };
        let bundle_path = dir.join("Piano-7.sfz");
        export_patch_to_sfz(&bundle_path, &patch).unwrap();

        let shared = SharedState::default();
        *shared.resource_dir.write() = Some(dir.to_string_lossy().into_owned());
        *shared.instrument_path.lock() = Some(bundle_path);
        assert_eq!(
            resource_files(&shared),
            vec![
                String::from("Piano-7.sfz"),
                String::from("Piano-7_samples/001_Drums_kick.wav"),
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn required_output_bus_count_prefers_longer_of_names_and_assignments() {
        let no_groups = Vec::new();
        let no_zones = Vec::new();
        assert_eq!(required_output_bus_count(&[], &no_groups, &no_zones), 1);
        let names = vec![String::from("Main"), String::from("Bus 1")];
        assert_eq!(required_output_bus_count(&names, &no_groups, &no_zones), 2);

        let mut zone = SampleZone::new_basic(
            String::from("z"),
            Vec::new(),
            60,
            60,
            0,
            127,
            String::from("g"),
        );
        zone.output = 4;
        let zones = vec![zone];
        assert_eq!(required_output_bus_count(&[], &no_groups, &zones), 5);
        assert_eq!(required_output_bus_count(&names, &no_groups, &zones), 5);
    }

    #[test]
    fn add_rename_remove_output_manages_bus_names() {
        let shared = SharedState::default();
        assert_eq!(*shared.output_names.load(), vec![String::from("Main")]);

        shared.add_output();
        assert_eq!(
            *shared.output_names.load(),
            vec![String::from("Main"), String::from("Bus 1")]
        );

        shared.rename_output(1, String::from("  Reverb  "));
        assert_eq!(shared.output_names.load()[1], "Reverb");

        shared.rename_output(1, String::from("   "));
        assert_eq!(shared.output_names.load()[1], "Bus 1");

        // Main is not renamable or removable.
        shared.rename_output(0, String::from("Other"));
        shared.remove_output(0);
        assert_eq!(
            *shared.output_names.load(),
            vec![String::from("Main"), String::from("Bus 1")]
        );

        shared.remove_output(1);
        assert_eq!(*shared.output_names.load(), vec![String::from("Main")]);
    }

    #[test]
    fn remove_output_renumbers_zone_and_group_assignments() {
        let shared = SharedState::default();
        let mut zones = Vec::new();
        for output in [0u16, 1, 3] {
            let mut zone = SampleZone::new_basic(
                String::from("z"),
                Vec::new(),
                60,
                60,
                0,
                127,
                String::from("g"),
            );
            zone.output = output;
            zones.push(zone);
        }
        shared.zones.store(Arc::new(zones));
        let mut groups = Vec::new();
        for output in [2u16, 3] {
            let mut group = SampleGroup::new(String::from("g"));
            group.output = output;
            groups.push(group);
        }
        shared.groups.store(Arc::new(groups));
        shared.output_names.store(Arc::new(vec![
            String::from("Main"),
            String::from("Bus 1"),
            String::from("Bus 2"),
            String::from("Bus 3"),
        ]));

        shared.remove_output(1);

        assert_eq!(shared.output_names.load().len(), 3);
        let zone_outputs: Vec<u16> = shared.zones.load().iter().map(|zone| zone.output).collect();
        assert_eq!(zone_outputs, vec![0, 0, 2]);
        let group_outputs: Vec<u16> = shared
            .groups
            .load()
            .iter()
            .map(|group| group.output)
            .collect();
        assert_eq!(group_outputs, vec![1, 2]);
    }

    #[test]
    fn output_bus_label_falls_back_for_missing_names() {
        let names = vec![String::from("Main"), String::from("Reverb")];
        assert_eq!(output_bus_label(&names, 0), "Main");
        assert_eq!(output_bus_label(&names, 1), "Reverb");
        assert_eq!(output_bus_label(&names, 2), "Bus 2");
        let names = vec![String::from("Main"), String::from("  ")];
        assert_eq!(output_bus_label(&names, 1), "Bus 1");
    }
}
