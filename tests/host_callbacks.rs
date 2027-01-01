use maolan_plugins::common::bus::{self, PluginType};
use maolan_plugins::common::instances::InstanceState;
use maolan_plugins::eq::params::{PARAMS, ParamId, ParamIdExt, ParamStore};
use maolan_plugins::eq::plugin as eq_plugin;
use maolan_plugins::eq::plugin::SharedState;
use maolan_plugins::{compressor, deesser, gate, limiter};

use maolan_clap::ffi::{
    CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT, CLAP_TRACK_INFO_HAS_TRACK_NAME, clap_host,
    clap_host_audio_ports, clap_host_gui, clap_host_latency, clap_host_params, clap_host_state,
    clap_hostrack_info, clap_plugin, clap_track_info,
};
use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;
use std::sync::atomic::{AtomicU32, Ordering};

type PluginFactory = unsafe fn(*const clap_host, *const c_char) -> *const clap_plugin;

static MARK_DIRTY_CALLS: AtomicU32 = AtomicU32::new(0);
static FLUSH_CALLS: AtomicU32 = AtomicU32::new(0);
static RESCAN_CALLS: AtomicU32 = AtomicU32::new(0);
static LATENCY_CALLS: AtomicU32 = AtomicU32::new(0);
static GUI_CLOSED_CALLS: AtomicU32 = AtomicU32::new(0);

unsafe extern "C-unwind" fn mock_mark_dirty(_host: *const clap_host) {
    MARK_DIRTY_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C-unwind" fn mock_request_flush(_host: *const clap_host) {
    FLUSH_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C-unwind" fn mock_rescan(_host: *const clap_host, _flags: u32) {
    RESCAN_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C-unwind" fn mock_latency_changed(_host: *const clap_host) {
    LATENCY_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C-unwind" fn mock_gui_closed(_host: *const clap_host, _was_destroyed: bool) {
    GUI_CLOSED_CALLS.fetch_add(1, Ordering::SeqCst);
}

static MOCK_STATE_EXT: clap_host_state = clap_host_state {
    mark_dirty: Some(mock_mark_dirty),
};
static MOCK_PARAMS_EXT: clap_host_params = clap_host_params {
    rescan: None,
    clear: None,
    request_flush: Some(mock_request_flush),
};
static MOCK_AUDIO_PORTS_EXT: clap_host_audio_ports = clap_host_audio_ports {
    is_rescan_flag_supported: None,
    rescan: Some(mock_rescan),
};
static MOCK_LATENCY_EXT: clap_host_latency = clap_host_latency {
    changed: Some(mock_latency_changed),
};
static MOCK_GUI_EXT: clap_host_gui = clap_host_gui {
    resize_hints_changed: None,
    request_resize: None,
    request_show: None,
    request_hide: None,
    closed: Some(mock_gui_closed),
};

unsafe extern "C-unwind" fn mock_track_info_get(
    _host: *const clap_host,
    info: *mut clap_track_info,
) -> bool {
    unsafe {
        (*info).flags = u64::from(CLAP_TRACK_INFO_HAS_TRACK_NAME);
        let name = b"Guitar\0";
        std::ptr::copy_nonoverlapping(name.as_ptr().cast(), (*info).name.as_mut_ptr(), name.len());
    }
    true
}

static MOCK_TRACK_INFO_EXT: clap_hostrack_info = clap_hostrack_info {
    get: Some(mock_track_info_get),
};

unsafe extern "C-unwind" fn mock_get_extension(
    _host: *const clap_host,
    id: *const c_char,
) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == c"clap.state" {
        return &raw const MOCK_STATE_EXT as *const c_void;
    }
    if id == c"clap.params" {
        return &raw const MOCK_PARAMS_EXT as *const c_void;
    }
    if id == c"clap.audio-ports" {
        return &raw const MOCK_AUDIO_PORTS_EXT as *const c_void;
    }
    if id == c"clap.latency" {
        return &raw const MOCK_LATENCY_EXT as *const c_void;
    }
    if id == c"clap.gui" {
        return &raw const MOCK_GUI_EXT as *const c_void;
    }
    if id == CLAP_EXT_TRACK_INFO || id == CLAP_EXT_TRACK_INFO_COMPAT {
        return &raw const MOCK_TRACK_INFO_EXT as *const c_void;
    }
    std::ptr::null()
}

unsafe extern "C-unwind" fn mock_noop(_host: *const clap_host) {}

fn mock_host() -> clap_host {
    clap_host {
        clap_version: maolan_clap::ffi::CLAP_VERSION,
        host_data: null::<c_void>() as *mut c_void,
        name: null(),
        vendor: null(),
        url: null(),
        version: null(),
        get_extension: Some(mock_get_extension),
        request_restart: Some(mock_noop),
        request_process: Some(mock_noop),
        request_callback: Some(mock_noop),
    }
}

/// The plugin must request host extensions by the standard CLAP IDs
/// ("clap.state", "clap.params", ...). This guards against the
/// "clap.host.state"-style ID regression that silently disabled every
/// host callback against the Maolan plugin host.
#[test]
fn host_callbacks_reach_the_host() {
    let params = ParamStore::new(&PARAMS);
    let host = mock_host();
    let shared = SharedState::<ParamId>::new(params, &raw const host, 2);

    shared.mark_dirty();
    assert!(
        MARK_DIRTY_CALLS.load(Ordering::SeqCst) > 0,
        "mark_dirty did not reach the host"
    );

    shared.request_flush();
    assert!(
        FLUSH_CALLS.load(Ordering::SeqCst) > 0,
        "request_flush did not reach the host"
    );

    shared.request_audio_ports_rescan();
    assert!(
        RESCAN_CALLS.load(Ordering::SeqCst) > 0,
        "request_audio_ports_rescan did not reach the host"
    );

    shared.request_latency_changed();
    assert!(
        LATENCY_CALLS.load(Ordering::SeqCst) > 0,
        "request_latency_changed did not reach the host"
    );

    shared.request_gui_closed();
    assert!(
        GUI_CLOSED_CALLS.load(Ordering::SeqCst) > 0,
        "request_gui_closed did not reach the host"
    );
}

#[test]
fn eq_parameter_notifications_request_a_host_flush() {
    let params = ParamStore::new(&PARAMS);
    let host = mock_host();
    let shared = SharedState::<ParamId>::new(params, &raw const host, 2);
    let before = FLUSH_CALLS.load(Ordering::SeqCst);

    shared.mark_gesture_begin_pending(ParamId::Para1On);
    shared.mark_param_notification_pending(ParamId::Para1On);
    assert!(FLUSH_CALLS.load(Ordering::SeqCst) > before);

    let before = FLUSH_CALLS.load(Ordering::SeqCst);
    shared.mark_gesture_end_pending(ParamId::Para1On);

    assert!(FLUSH_CALLS.load(Ordering::SeqCst) > before);
}

/// Session-state versioning sanity: the latency helper is exercised against
/// the same SharedState construction path used above.
#[test]
fn shared_state_reports_defaults_cleanly() {
    let params = ParamStore::new(&PARAMS);
    let host = mock_host();
    let shared = SharedState::<ParamId>::new(params, &raw const host, 2);
    assert_eq!(eq_plugin::latency_samples(&shared.params), 0);
}

#[test]
fn instance_plugins_register_through_their_factory_entry_points() {
    let name = format!("/maolan-test-factories-{}", std::process::id());
    let _ = maolan_plugins::common::shm::ShmMapping::unlink(&name);
    bus::init_billboard(&name).expect("test billboard should initialize");

    let host = mock_host();
    let factories: [(PluginFactory, &CStr, PluginType); 4] = [
        (
            compressor::clap_create_plugin,
            c"rs.maolan.compressor",
            PluginType::Compressor,
        ),
        (
            deesser::clap_create_plugin,
            c"rs.maolan.deesser",
            PluginType::Deesser,
        ),
        (
            gate::clap_create_plugin,
            c"rs.maolan.gate",
            PluginType::Gate,
        ),
        (
            limiter::clap_create_plugin,
            c"rs.maolan.limiter",
            PluginType::Limiter,
        ),
    ];
    let mut plugins = Vec::new();
    for (create, id, _) in factories {
        let plugin = unsafe { create(&raw const host, id.as_ptr()) };
        assert!(!plugin.is_null(), "factory failed for {id:?}");
        plugins.push(plugin);
    }

    let mut instances = bus::discover(|data| {
        matches!(
            data.plugin_type,
            PluginType::Compressor | PluginType::Deesser | PluginType::Gate | PluginType::Limiter
        )
    });
    instances.sort_by_key(|data| data.plugin_type as u32);
    assert_eq!(instances.len(), 4);
    assert_eq!(instances[0].plugin_type, PluginType::Compressor);
    assert_eq!(instances[1].plugin_type, PluginType::Deesser);
    assert_eq!(instances[2].plugin_type, PluginType::Limiter);
    assert_eq!(instances[3].plugin_type, PluginType::Gate);
    assert!(
        instances
            .iter()
            .all(|instance| instance.track_name() == "Guitar")
    );
    assert!(
        instances
            .iter()
            .filter(|instance| {
                matches!(
                    instance.plugin_type,
                    PluginType::Deesser | PluginType::Gate | PluginType::Limiter
                )
            })
            .all(|instance| instance.history_slot().is_some())
    );

    let compressor = instances[0];
    let mut parameters = bus::PluginParameters::default();
    assert!(bus::read_plugin_parameters(
        compressor.slot_index(),
        &mut parameters
    ));
    assert!(parameters.revision > 0);
    assert_eq!(
        parameters.values[compressor::params::ParamId::BandCount.as_index()],
        1.0
    );
    assert_eq!(
        parameters.values[compressor::params::ParamId::B1Threshold.as_index()],
        -3.0
    );
    assert_eq!(
        parameters.values[compressor::params::ParamId::B1Range.as_index()],
        compressor::params::PARAMS[compressor::params::ParamId::B1Range.as_index()].default
    );

    let mut edited = parameters;
    edited.values[compressor::params::ParamId::BandCount.as_index()] = 2.0;
    edited.values[compressor::params::ParamId::Split1.as_index()] = 400.0;
    let mut compressor_window = InstanceState::new(compressor.slot_index(), PluginType::Compressor);
    compressor_window.sync_own_parameters(edited);
    let mut published = bus::PluginParameters::default();
    assert!(bus::read_plugin_parameters(
        compressor.slot_index(),
        &mut published
    ));
    assert_eq!(
        published.values[compressor::params::ParamId::BandCount.as_index()],
        2.0
    );
    assert_eq!(
        published.values[compressor::params::ParamId::Split1.as_index()],
        400.0
    );

    let eq =
        unsafe { eq_plugin::clap_create_plugin(&raw const host, c"rs.maolan.equalizer".as_ptr()) };
    assert!(!eq.is_null());
    plugins.push(eq);
    let eq_instance = bus::discover(|data| data.plugin_type == PluginType::Eq)
        .into_iter()
        .next()
        .expect("EQ should register");
    let mut eq_parameters = bus::EqParameters::default();
    assert!(bus::read_eq_parameters(
        eq_instance.slot_index(),
        &mut eq_parameters
    ));
    eq_parameters.values[ParamId::para_on(0).as_index()] = 1.0;
    eq_parameters.values[ParamId::para_freq(0).as_index()] = 1_000.0;
    eq_parameters.values[ParamId::para_gain(0).as_index()] = 6.0;
    let eq_levels = bus::EqLevels {
        input: [-12.0, -13.0],
        ..bus::EqLevels::default()
    };
    let mut eq_window = InstanceState::new(eq_instance.slot_index(), PluginType::Eq);
    eq_window.sync_own_eq_parameters(eq_parameters, eq_levels);
    let mut published_eq = bus::EqParameters::default();
    let mut published_levels = bus::EqLevels::default();
    assert!(bus::read_eq_parameters(
        eq_instance.slot_index(),
        &mut published_eq
    ));
    assert!(bus::read_eq_levels(
        eq_instance.slot_index(),
        &mut published_levels
    ));
    assert_eq!(published_eq.values[ParamId::para_on(0).as_index()], 1.0);
    assert_eq!(published_eq.values[ParamId::para_gain(0).as_index()], 6.0);
    assert_eq!(published_levels.input, [-12.0, -13.0]);

    let live_eq = SharedState::new(ParamStore::new(&PARAMS), std::ptr::null(), 2);
    live_eq.set_own_slot(eq_instance.slot_index());
    live_eq.set_param_outbound_only(ParamId::para_freq(0), 2_000.0);
    let mut published_before_gui = bus::EqParameters::default();
    assert!(bus::read_eq_parameters(
        eq_instance.slot_index(),
        &mut published_before_gui
    ));
    assert_eq!(
        published_before_gui.values[ParamId::para_freq(0).as_index()],
        2_000.0
    );

    for plugin in plugins {
        unsafe {
            ((*plugin).destroy.expect("destroy callback"))(plugin);
        }
    }
    assert!(
        bus::discover(|data| matches!(
            data.plugin_type,
            PluginType::Compressor
                | PluginType::Deesser
                | PluginType::Gate
                | PluginType::Limiter
                | PluginType::Eq
        ))
        .is_empty()
    );
}
