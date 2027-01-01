use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{peak_history::WAVEFORM_POINTS, slot::SeqLockSlot};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FftData {
    pub valid_bins: usize,
    pub bins: [f32; 1024],
}

impl Default for FftData {
    fn default() -> Self {
        Self {
            valid_bins: 0,
            bins: [0.0; 1024],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EqBand {
    pub freq: f32,
    pub gain: f32,
    pub q: f32,
    pub on: bool,
    pub typ: u8,
    pub slope: u8,
    pub placement: u8,
    pub dyn_on: bool,
    pub dyn_threshold: f32,
    pub gr_db: f32,
}

impl Default for EqBand {
    fn default() -> Self {
        Self {
            freq: 1000.0,
            gain: 0.0,
            q: 1.0,
            on: false,
            typ: 0,
            slope: 0,
            placement: 0,
            dyn_on: false,
            dyn_threshold: -24.0,
            gr_db: 0.0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EqBands {
    pub len: usize,
    pub bands: [EqBand; 64],
}

impl Default for EqBands {
    fn default() -> Self {
        Self {
            len: 0,
            bands: [EqBand::default(); 64],
        }
    }
}

pub const EQ_PARAM_COUNT: usize = 526;
pub const PLUGIN_PARAM_COUNT: usize = 268;
pub const EQ_SPECTRUM_BINS: usize = 192;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginParameters {
    pub revision: u64,
    pub values: [f64; PLUGIN_PARAM_COUNT],
}

impl Default for PluginParameters {
    fn default() -> Self {
        Self {
            revision: 0,
            values: [0.0; PLUGIN_PARAM_COUNT],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqParameters {
    pub revision: u64,
    pub values: [f64; EQ_PARAM_COUNT],
    pub listen_band: u32,
    pub dyn_visual_band: u32,
}

impl Default for EqParameters {
    fn default() -> Self {
        Self {
            revision: 0,
            values: [0.0; EQ_PARAM_COUNT],
            listen_band: 32,
            dyn_visual_band: 32,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct EqLevels {
    pub input: [f32; 2],
    pub output: [f32; 2],
    pub pre_spectrum: [[f32; EQ_SPECTRUM_BINS]; 2],
    pub post_spectrum: [[f32; EQ_SPECTRUM_BINS]; 2],
    pub band_gr_db: [f32; 32],
}

impl Default for EqLevels {
    fn default() -> Self {
        Self {
            input: [-90.0; 2],
            output: [-90.0; 2],
            pre_spectrum: [[-90.0; EQ_SPECTRUM_BINS]; 2],
            post_spectrum: [[-90.0; EQ_SPECTRUM_BINS]; 2],
            band_gr_db: [0.0; 32],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CompressorGrData {
    pub valid_bands: usize,
    pub gr_db: [f32; 32],
}

impl Default for CompressorGrData {
    fn default() -> Self {
        Self {
            valid_bands: 0,
            gr_db: [0.0; 32],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PeakHistoryData {
    pub write_index: u64,
    pub write_position: f32,
    pub _padding: u32,
    pub input_peaks: [[f32; WAVEFORM_POINTS]; 2],
    pub output_peaks: [[f32; WAVEFORM_POINTS]; 2],
    pub reduction: [[f32; WAVEFORM_POINTS]; 2],
    pub input_levels: [f32; 2],
    pub output_levels: [f32; 2],
}

impl Default for PeakHistoryData {
    fn default() -> Self {
        Self {
            write_index: 0,
            write_position: 0.0,
            _padding: 0,
            input_peaks: [[0.0; WAVEFORM_POINTS]; 2],
            output_peaks: [[0.0; WAVEFORM_POINTS]; 2],
            reduction: [[0.0; WAVEFORM_POINTS]; 2],
            input_levels: [-90.0; 2],
            output_levels: [-90.0; 2],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PluginType {
    Eq,
    Drums,
    Compressor,
    Deesser,
    Delay,
    Limiter,
    Reverb,
    Saturator,
    Stereo,
    Kick,
    MaolanModeler,
    Synth,
    Gate,
}

pub const BILLBOARD_MAGIC: u32 = 0x4D414F4C;
pub const BILLBOARD_VERSION: u32 = 7;
pub const MAX_SLOTS: usize = 64;
pub const TRACK_NAME_CAPACITY: usize = 128;

#[repr(C, align(256))]
pub struct BillboardHeader {
    pub magic: u32,
    pub version: u32,
    pub max_slots: u32,
    pub _pad1: u32,
    pub needs: AtomicU32,
    pub history_clients: AtomicU32,
    pub registry_version: AtomicU64,
    pub _reserved: [u8; 256 - 32],
}

#[repr(C)]
pub struct BillboardSlot {
    pub active: AtomicU32,
    pub _pad1: u32,
    pub instance_id: u64,
    pub plugin_type: u32,
    pub _pad2: u32,
    pub needs_mask: AtomicU32,
    pub data_mask: AtomicU32,
    pub _pad3: u32,
    pub _pad4: u32,
    pub fft_slot: SeqLockSlot<FftData>,
    pub bands_slot: SeqLockSlot<EqBands>,
    pub gr_slot: SeqLockSlot<CompressorGrData>,
    pub params_slot: SeqLockSlot<EqParameters>,
    pub command_slot: SeqLockSlot<EqParameters>,
    pub levels_slot: SeqLockSlot<EqLevels>,
    pub plugin_params_slot: SeqLockSlot<PluginParameters>,
    pub plugin_command_slot: SeqLockSlot<PluginParameters>,
    pub history_slot: SeqLockSlot<PeakHistoryData>,
    pub track_name: [u8; TRACK_NAME_CAPACITY],
}

pub const BILLBOARD_SIZE: usize =
    std::mem::size_of::<BillboardHeader>() + MAX_SLOTS * std::mem::size_of::<BillboardSlot>();

const _: () = assert!(std::mem::size_of::<BillboardHeader>() == 256);
const _: () = assert!(std::mem::align_of::<BillboardHeader>() == 256);
const _: () = assert!(std::mem::size_of::<BillboardSlot>() == 71432);
const _: () = assert!(std::mem::align_of::<BillboardSlot>() == 8);

use std::sync::OnceLock;

static BILLBOARD_NAME: OnceLock<String> = OnceLock::new();
static BILLBOARD: OnceLock<super::shm::ShmMapping> = OnceLock::new();

fn with_billboard<T>(f: impl FnOnce(*mut u8) -> T) -> Option<T> {
    BILLBOARD.get().map(|m| f(m.as_ptr()))
}

unsafe fn header_mut(ptr: *mut u8) -> &'static mut BillboardHeader {
    unsafe { &mut *(ptr as *mut BillboardHeader) }
}

unsafe fn slot_ptr(ptr: *mut u8, index: usize) -> *mut BillboardSlot {
    let base = unsafe { ptr.add(std::mem::size_of::<BillboardHeader>()) };
    unsafe { base.add(index * std::mem::size_of::<BillboardSlot>()) as *mut BillboardSlot }
}

pub fn default_billboard_name() -> String {
    #[cfg(unix)]
    let user = unsafe { libc::getuid() };
    #[cfg(windows)]
    let user = 0;
    format!("/maolan-billboard-v{}-{user}", BILLBOARD_VERSION)
}

pub fn init_billboard(name: &str) -> Result<(), String> {
    BILLBOARD_NAME
        .set(name.to_string())
        .map_err(|_| "billboard already initialised".to_string())?;

    let (mapping, created) = super::shm::open_or_create(name, BILLBOARD_SIZE)?;

    if created {
        unsafe {
            std::ptr::write_bytes(mapping.as_ptr(), 0, BILLBOARD_SIZE);
            let h = header_mut(mapping.as_ptr());
            std::ptr::write(
                h,
                BillboardHeader {
                    magic: BILLBOARD_MAGIC,
                    version: BILLBOARD_VERSION,
                    max_slots: MAX_SLOTS as u32,
                    _pad1: 0,
                    needs: AtomicU32::new(0),
                    history_clients: AtomicU32::new(0),
                    registry_version: AtomicU64::new(0),
                    _reserved: [0; 256 - 32],
                },
            );
        }
    } else {
        let h = unsafe { header_mut(mapping.as_ptr()) };
        if h.magic != BILLBOARD_MAGIC {
            return Err(format!(
                "billboard magic mismatch: expected {:08x}, got {:08x}",
                BILLBOARD_MAGIC, h.magic
            ));
        }
        if h.version != BILLBOARD_VERSION {
            return Err(format!(
                "billboard version mismatch: expected {}, got {}",
                BILLBOARD_VERSION, h.version
            ));
        }
    }

    BILLBOARD
        .set(mapping)
        .map_err(|_| "billboard mapping already set".to_string())?;

    Ok(())
}

pub type InstanceId = u64;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_instance_id() -> InstanceId {
    let counter = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    (u64::from(std::process::id()) << 32) | (counter & u64::from(u32::MAX))
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    let result = unsafe { libc::kill(pid as i32, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    type Handle = *mut std::ffi::c_void;
    unsafe extern "system" {
        #[link_name = "OpenProcess"]
        fn open_process(access: u32, inherit: i32, process_id: u32) -> Handle;
        #[link_name = "WaitForSingleObject"]
        fn wait_for_object(handle: Handle, milliseconds: u32) -> u32;
        #[link_name = "CloseHandle"]
        fn close_handle(handle: Handle) -> i32;
        #[link_name = "GetLastError"]
        fn get_last_error() -> u32;
    }

    const ERROR_INVALID_PARAMETER: u32 = 87;

    let process = unsafe { open_process(0x0010_0000, 0, pid) };
    if process.is_null() {
        return unsafe { get_last_error() } != ERROR_INVALID_PARAMETER;
    }
    let alive = unsafe { wait_for_object(process, 0) } != 0;
    unsafe {
        close_handle(process);
    }
    alive
}

fn instance_is_alive(id: InstanceId) -> bool {
    let pid = (id >> 32) as u32;
    pid == 0 || process_is_alive(pid)
}

pub fn register(id: InstanceId, mut data: PluginSharedData) -> PluginSharedData {
    with_billboard(|ptr| unsafe {
        let h = header_mut(ptr);
        for i in 0..MAX_SLOTS {
            let slot = &mut *slot_ptr(ptr, i);
            if slot
                .active
                .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                slot.instance_id = id;
                slot.plugin_type = data.plugin_type as u32;
                slot.needs_mask.store(data.needs_mask, Ordering::Relaxed);
                slot.data_mask.store(data.data_mask, Ordering::Relaxed);
                slot.track_name = data.track_name;

                if let Some(fft) = data.fft_data {
                    slot.fft_slot.write(|f| *f = fft);
                }
                if let Some(bands) = data.bands_data {
                    slot.bands_slot.write(|b| *b = bands);
                }
                if let Some(gr) = data.gr_data {
                    slot.gr_slot.write(|g| *g = gr);
                }
                if data.data_mask & HAS_HISTORY != 0 {
                    slot.history_slot
                        .write(|history| *history = PeakHistoryData::default());
                }
                if data.plugin_type == PluginType::Eq {
                    slot.params_slot.write(|p| *p = EqParameters::default());
                    slot.command_slot.write(|p| *p = EqParameters::default());
                    slot.levels_slot.write(|l| *l = EqLevels::default());
                } else if matches!(
                    data.plugin_type,
                    PluginType::Compressor
                        | PluginType::Deesser
                        | PluginType::Gate
                        | PluginType::Limiter
                ) {
                    slot.plugin_params_slot
                        .write(|p| *p = PluginParameters::default());
                    slot.plugin_command_slot
                        .write(|p| *p = PluginParameters::default());
                }

                slot.active.store(1, Ordering::Release);
                h.registry_version.fetch_add(1, Ordering::AcqRel);
                data.slot_index = i as u32;
                return data;
            }
        }
        data
    })
    .unwrap_or(data)
}

pub fn update_track_name(slot_index: u32, name: &str) {
    if slot_index >= MAX_SLOTS as u32 {
        return;
    }
    let encoded = encode_track_name(name);
    with_billboard(|ptr| unsafe {
        let h = header_mut(ptr);
        let slot = &mut *slot_ptr(ptr, slot_index as usize);
        if slot.active.load(Ordering::Acquire) == 1 && slot.track_name != encoded {
            slot.track_name = encoded;
            h.registry_version.fetch_add(1, Ordering::AcqRel);
        }
    });
}

fn with_eq_slot<T>(slot_index: u32, f: impl FnOnce(&BillboardSlot) -> T) -> Option<T> {
    if slot_index >= MAX_SLOTS as u32 {
        return None;
    }
    with_billboard(|ptr| unsafe {
        let slot = &*slot_ptr(ptr, slot_index as usize);
        if slot.active.load(Ordering::Acquire) == 1 && slot.plugin_type == PluginType::Eq as u32 {
            Some(f(slot))
        } else {
            None
        }
    })
    .flatten()
}

pub fn read_eq_parameters(slot_index: u32, out: &mut EqParameters) -> bool {
    with_eq_slot(slot_index, |slot| slot.params_slot.read(out)).unwrap_or(false)
}

pub fn write_eq_parameters(slot_index: u32, parameters: &EqParameters) {
    with_eq_slot(slot_index, |slot| {
        slot.params_slot.write(|current| {
            if parameters.revision >= current.revision {
                *current = *parameters;
            }
        });
    });
}

pub fn read_eq_commands(slot_index: u32, out: &mut EqParameters) -> bool {
    with_eq_slot(slot_index, |slot| slot.command_slot.read(out)).unwrap_or(false)
}

pub fn write_eq_commands(slot_index: u32, parameters: &EqParameters) {
    with_eq_slot(slot_index, |slot| {
        slot.command_slot.write(|current| *current = *parameters);
    });
}

pub fn read_eq_levels(slot_index: u32, out: &mut EqLevels) -> bool {
    with_eq_slot(slot_index, |slot| slot.levels_slot.read(out)).unwrap_or(false)
}

pub fn write_eq_levels(slot_index: u32, levels: &EqLevels) {
    with_eq_slot(slot_index, |slot| {
        slot.levels_slot.write(|current| *current = *levels);
    });
}

fn with_plugin_slot<T>(slot_index: u32, f: impl FnOnce(&BillboardSlot) -> T) -> Option<T> {
    if slot_index >= MAX_SLOTS as u32 {
        return None;
    }
    with_billboard(|ptr| unsafe {
        let slot = &*slot_ptr(ptr, slot_index as usize);
        if slot.active.load(Ordering::Acquire) == 1
            && matches!(
                plugin_type_from_u32(slot.plugin_type),
                PluginType::Compressor
                    | PluginType::Deesser
                    | PluginType::Gate
                    | PluginType::Limiter
            )
        {
            Some(f(slot))
        } else {
            None
        }
    })
    .flatten()
}

pub fn read_plugin_parameters(slot_index: u32, out: &mut PluginParameters) -> bool {
    with_plugin_slot(slot_index, |slot| slot.plugin_params_slot.read(out)).unwrap_or(false)
}

pub fn write_plugin_parameters(slot_index: u32, parameters: &PluginParameters) {
    with_plugin_slot(slot_index, |slot| {
        slot.plugin_params_slot.write(|current| {
            if parameters.revision >= current.revision {
                *current = *parameters;
            }
        });
    });
}

pub fn read_plugin_commands(slot_index: u32, out: &mut PluginParameters) -> bool {
    with_plugin_slot(slot_index, |slot| slot.plugin_command_slot.read(out)).unwrap_or(false)
}

pub fn write_plugin_commands(slot_index: u32, parameters: &PluginParameters) {
    with_plugin_slot(slot_index, |slot| {
        slot.plugin_command_slot
            .write(|current| *current = *parameters);
    });
}

pub fn unregister(id: InstanceId) {
    with_billboard(|ptr| unsafe {
        let h = header_mut(ptr);
        for i in 0..MAX_SLOTS {
            let slot = &mut *slot_ptr(ptr, i);
            if slot.active.load(Ordering::Acquire) == 1 && slot.instance_id == id {
                slot.active.store(0, Ordering::Release);
                h.registry_version.fetch_add(1, Ordering::AcqRel);
                return;
            }
        }
    });
}

pub fn registry_version() -> u64 {
    with_billboard(|ptr| unsafe { header_mut(ptr).registry_version.load(Ordering::Acquire) })
        .unwrap_or(0)
}

pub fn discover(filter: impl Fn(&PluginSharedData) -> bool) -> Vec<PluginSharedData> {
    with_billboard(|ptr| unsafe {
        let h = header_mut(ptr);
        let mut out = Vec::new();
        for i in 0..MAX_SLOTS {
            let slot = &*slot_ptr(ptr, i);
            if slot.active.load(Ordering::Acquire) == 1 {
                if !instance_is_alive(slot.instance_id) {
                    if slot
                        .active
                        .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        h.registry_version.fetch_add(1, Ordering::AcqRel);
                    }
                    continue;
                }
                let data = PluginSharedData {
                    plugin_type: plugin_type_from_u32(slot.plugin_type),
                    slot_index: i as u32,
                    needs_mask: slot.needs_mask.load(Ordering::Relaxed),
                    data_mask: slot.data_mask.load(Ordering::Relaxed),
                    fft_data: None,
                    bands_data: None,
                    gr_data: None,
                    track_name: slot.track_name,
                };
                if filter(&data) {
                    out.push(data);
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

pub fn get(id: InstanceId) -> Option<PluginSharedData> {
    with_billboard(|ptr| unsafe {
        for i in 0..MAX_SLOTS {
            let slot = &*slot_ptr(ptr, i);
            if slot.active.load(Ordering::Acquire) == 1 && slot.instance_id == id {
                return Some(PluginSharedData {
                    plugin_type: plugin_type_from_u32(slot.plugin_type),
                    slot_index: i as u32,
                    needs_mask: slot.needs_mask.load(Ordering::Relaxed),
                    data_mask: slot.data_mask.load(Ordering::Relaxed),
                    fft_data: None,
                    bands_data: None,
                    gr_data: None,
                    track_name: slot.track_name,
                });
            }
        }
        None
    })
    .flatten()
}

fn plugin_type_from_u32(v: u32) -> PluginType {
    match v {
        0 => PluginType::Eq,
        1 => PluginType::Drums,
        2 => PluginType::Compressor,
        3 => PluginType::Deesser,
        4 => PluginType::Delay,
        5 => PluginType::Limiter,
        6 => PluginType::Reverb,
        7 => PluginType::Saturator,
        8 => PluginType::Stereo,
        9 => PluginType::Kick,
        10 => PluginType::MaolanModeler,
        11 => PluginType::Synth,
        12 => PluginType::Gate,
        _ => PluginType::Eq,
    }
}

pub const HAS_FFT: u32 = 1;
pub const HAS_BANDS: u32 = 2;
pub const HAS_GR: u32 = 4;
pub const HAS_HISTORY: u32 = 8;

fn encode_track_name(name: &str) -> [u8; TRACK_NAME_CAPACITY] {
    let mut encoded = [0; TRACK_NAME_CAPACITY];
    let bytes = name.as_bytes();
    let len = bytes.len().min(TRACK_NAME_CAPACITY - 1);
    encoded[..len].copy_from_slice(&bytes[..len]);
    encoded
}

#[derive(Clone, Copy)]
pub struct PluginSharedData {
    pub plugin_type: PluginType,
    slot_index: u32,
    needs_mask: u32,
    data_mask: u32,
    fft_data: Option<FftData>,
    bands_data: Option<EqBands>,
    gr_data: Option<CompressorGrData>,
    pub track_name: [u8; TRACK_NAME_CAPACITY],
}

impl PluginSharedData {
    pub fn new(plugin_type: PluginType) -> Self {
        Self {
            plugin_type,
            slot_index: 0,
            needs_mask: 0,
            data_mask: 0,
            fft_data: None,
            bands_data: None,
            gr_data: None,
            track_name: [0; TRACK_NAME_CAPACITY],
        }
    }

    pub fn track_name(&self) -> String {
        let len = self
            .track_name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(TRACK_NAME_CAPACITY);
        String::from_utf8_lossy(&self.track_name[..len]).into_owned()
    }

    pub fn with_track_name(mut self, name: &str) -> Self {
        self.track_name = encode_track_name(name);
        self
    }

    pub fn plugin_type(&self) -> PluginType {
        self.plugin_type
    }

    pub fn slot_index(&self) -> u32 {
        self.slot_index
    }

    pub fn with_fft(mut self, data: FftData) -> Self {
        self.data_mask |= HAS_FFT;
        self.fft_data = Some(data);
        self
    }

    pub fn with_bands(mut self, data: EqBands) -> Self {
        self.data_mask |= HAS_BANDS;
        self.bands_data = Some(data);
        self
    }

    pub fn with_gr(mut self, data: CompressorGrData) -> Self {
        self.data_mask |= HAS_GR;
        self.gr_data = Some(data);
        self
    }

    pub fn with_history(mut self) -> Self {
        self.data_mask |= HAS_HISTORY;
        self
    }

    pub fn fft_slot(&self) -> Option<&SeqLockSlot<FftData>> {
        if self.data_mask & HAS_FFT == 0 {
            return None;
        }
        BILLBOARD.get().map(|m| unsafe {
            let slot = &*slot_ptr(m.as_ptr(), self.slot_index as usize);
            &slot.fft_slot
        })
    }

    pub fn bands_slot(&self) -> Option<&SeqLockSlot<EqBands>> {
        if self.data_mask & HAS_BANDS == 0 {
            return None;
        }
        BILLBOARD.get().map(|m| unsafe {
            let slot = &*slot_ptr(m.as_ptr(), self.slot_index as usize);
            &slot.bands_slot
        })
    }

    pub fn gr_slot(&self) -> Option<&SeqLockSlot<CompressorGrData>> {
        if self.data_mask & HAS_GR == 0 {
            return None;
        }
        BILLBOARD.get().map(|m| unsafe {
            let slot = &*slot_ptr(m.as_ptr(), self.slot_index as usize);
            &slot.gr_slot
        })
    }

    pub fn history_slot(&self) -> Option<&SeqLockSlot<PeakHistoryData>> {
        if self.data_mask & HAS_HISTORY == 0 {
            return None;
        }
        BILLBOARD.get().map(|m| unsafe {
            let slot = &*slot_ptr(m.as_ptr(), self.slot_index as usize);
            &slot.history_slot
        })
    }
}

pub const NEED_FFT: u32 = 1;
pub const NEED_BANDS: u32 = 2;
pub const NEED_GR: u32 = 4;
pub const NEED_HISTORY: u32 = 8;

pub fn add_needs(mask: u32) {
    with_billboard(|ptr| unsafe {
        let header = header_mut(ptr);
        if mask & NEED_HISTORY != 0 {
            header.history_clients.fetch_add(1, Ordering::AcqRel);
        }
        let other = mask & !NEED_HISTORY;
        if other != 0 {
            header.needs.fetch_or(other, Ordering::Relaxed);
        }
    });
}

pub fn remove_needs(mask: u32) {
    with_billboard(|ptr| unsafe {
        let header = header_mut(ptr);
        if mask & NEED_HISTORY != 0 {
            let _ =
                header
                    .history_clients
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |clients| {
                        Some(clients.saturating_sub(1))
                    });
        }
        let other = mask & !NEED_HISTORY;
        if other != 0 {
            header.needs.fetch_and(!other, Ordering::Relaxed);
        }
    });
}

pub fn needs(mask: u32) -> bool {
    with_billboard(|ptr| unsafe {
        let header = header_mut(ptr);
        let other = mask & !NEED_HISTORY;
        (other != 0 && header.needs.load(Ordering::Relaxed) & other != 0)
            || (mask & NEED_HISTORY != 0 && header.history_clients.load(Ordering::Acquire) > 0)
    })
    .unwrap_or(false)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Mutex, Once};

    static TEST_MUTEX: Mutex<()> = Mutex::new(());
    static TEST_INIT: Once = Once::new();

    pub(crate) fn setup() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_MUTEX.lock().unwrap();
        TEST_INIT.call_once(|| {
            let name = format!("/maolan-test-billboard-{}", std::process::id());

            let _ = crate::common::shm::ShmMapping::unlink(&name);
            let _ = init_billboard(&name);
        });
        guard
    }

    pub(crate) fn reset_billboard() {
        with_billboard(|ptr| unsafe {
            let h = header_mut(ptr);
            h.needs.store(0, Ordering::Relaxed);
            h.history_clients.store(0, Ordering::Relaxed);
            h.registry_version.store(0, Ordering::Relaxed);
            for i in 0..MAX_SLOTS {
                let slot = &mut *slot_ptr(ptr, i);
                slot.active.store(0, Ordering::Relaxed);
                slot.instance_id = 0;
            }
        });
    }

    #[test]
    fn billboard_init_creates_valid_header() {
        let _guard = setup();
        reset_billboard();
        reset_billboard();
        with_billboard(|ptr| unsafe {
            let h = header_mut(ptr);
            assert_eq!(h.magic, BILLBOARD_MAGIC);
            assert_eq!(h.version, BILLBOARD_VERSION);
            assert_eq!(h.max_slots, MAX_SLOTS as u32);
            assert_eq!(h.needs.load(Ordering::Relaxed), 0);
            assert_eq!(h.registry_version.load(Ordering::Relaxed), 0);
        })
        .unwrap();
    }

    #[test]
    fn plugin_type_ids_round_trip() {
        let types = [
            PluginType::Eq,
            PluginType::Drums,
            PluginType::Compressor,
            PluginType::Deesser,
            PluginType::Delay,
            PluginType::Limiter,
            PluginType::Reverb,
            PluginType::Saturator,
            PluginType::Stereo,
            PluginType::Kick,
            PluginType::MaolanModeler,
            PluginType::Synth,
            PluginType::Gate,
        ];
        for plugin_type in types {
            assert_eq!(plugin_type_from_u32(plugin_type as u32), plugin_type);
        }
    }

    #[test]
    fn billboard_register_and_discover() {
        let _guard = setup();
        reset_billboard();
        let id1 = next_instance_id();
        let data1 = PluginSharedData::new(PluginType::Eq).with_fft(FftData::default());
        let handle1 = register(id1, data1);

        let id2 = next_instance_id();
        let data2 = PluginSharedData::new(PluginType::Compressor).with_fft(FftData::default());
        let handle2 = register(id2, data2);

        let peers = discover(|_| true);
        assert_eq!(peers.len(), 2);

        let types: Vec<_> = peers.iter().map(|p| p.plugin_type).collect();
        assert!(types.contains(&PluginType::Eq));
        assert!(types.contains(&PluginType::Compressor));

        assert_ne!(handle1.slot_index, handle2.slot_index);

        unregister(id1);
        unregister(id2);
    }

    #[test]
    fn billboard_is_shared_per_user_and_layout_version() {
        let name = default_billboard_name();
        #[cfg(unix)]
        assert_eq!(
            name,
            format!("/maolan-billboard-v{}-{}", BILLBOARD_VERSION, unsafe {
                libc::getuid()
            })
        );
        #[cfg(windows)]
        assert_eq!(name, format!("/maolan-billboard-v{}-0", BILLBOARD_VERSION));
    }

    fn dead_process_id() -> u32 {
        #[cfg(unix)]
        let mut command = std::process::Command::new("true");
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/C", "exit", "0"]);
            command
        };
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn billboard_discovery_prunes_exited_processes() {
        let _guard = setup();
        reset_billboard();
        let id = u64::from(dead_process_id()) << 32;
        register(id, PluginSharedData::new(PluginType::Eq));
        assert_eq!(discover(|_| true).len(), 0);
        with_billboard(|ptr| unsafe {
            let slot = &*slot_ptr(ptr, 0);
            assert_eq!(slot.active.load(Ordering::Acquire), 0);
        });
    }

    #[cfg(windows)]
    #[test]
    fn missing_process_is_not_alive() {
        assert!(!process_is_alive(u32::MAX));
    }

    #[test]
    fn billboard_track_name_updates_are_discoverable() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let handle = register(
            id,
            PluginSharedData::new(PluginType::Eq).with_track_name("Before"),
        );
        update_track_name(handle.slot_index(), "Guitar");
        assert_eq!(get(id).unwrap().track_name(), "Guitar");
        let version = registry_version();
        update_track_name(handle.slot_index(), "Guitar");
        assert_eq!(registry_version(), version);
        unregister(id);
    }

    #[test]
    fn billboard_concurrent_registration_claims_unique_slots() {
        let _guard = setup();
        reset_billboard();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
        let ids = std::thread::scope(|scope| {
            let mut threads = Vec::new();
            for _ in 0..8 {
                let barrier = std::sync::Arc::clone(&barrier);
                threads.push(scope.spawn(move || {
                    let id = next_instance_id();
                    assert_eq!(id >> 32, u64::from(std::process::id()));
                    barrier.wait();
                    register(
                        id,
                        PluginSharedData::new(PluginType::Eq).with_fft(FftData::default()),
                    );
                    id
                }));
            }
            barrier.wait();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });

        let peers = discover(|_| true);
        assert_eq!(peers.len(), 8);
        let slots = peers
            .iter()
            .map(|peer| peer.slot_index())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(slots.len(), 8);
        for id in ids {
            unregister(id);
        }
    }

    #[test]
    fn billboard_unregister_frees_slot() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let data = PluginSharedData::new(PluginType::Delay).with_fft(FftData::default());
        register(id, data);
        assert_eq!(discover(|_| true).len(), 1);

        unregister(id);
        assert!(discover(|_| true).is_empty());
    }

    #[test]
    fn billboard_get_by_id() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let data = PluginSharedData::new(PluginType::Reverb).with_fft(FftData::default());
        register(id, data);

        let found = get(id).expect("should find registered plugin");
        assert_eq!(found.plugin_type, PluginType::Reverb);

        let not_found = get(99999);
        assert!(not_found.is_none());

        unregister(id);
    }

    #[test]
    fn billboard_needs_mask() {
        let _guard = setup();
        reset_billboard();
        assert!(!needs(NEED_FFT));
        add_needs(NEED_FFT);
        assert!(needs(NEED_FFT));
        assert!(!needs(NEED_BANDS));

        add_needs(NEED_BANDS);
        assert!(needs(NEED_BANDS));

        remove_needs(NEED_FFT);
        assert!(!needs(NEED_FFT));
        assert!(needs(NEED_BANDS));

        remove_needs(NEED_BANDS);
        assert!(!needs(NEED_BANDS));
    }

    #[test]
    fn history_is_needed_until_the_last_window_closes() {
        let _guard = setup();
        reset_billboard();
        add_needs(NEED_HISTORY);
        add_needs(NEED_HISTORY);
        assert!(needs(NEED_HISTORY));

        remove_needs(NEED_HISTORY);
        assert!(needs(NEED_HISTORY));

        remove_needs(NEED_HISTORY);
        assert!(!needs(NEED_HISTORY));

        remove_needs(NEED_HISTORY);
        assert!(!needs(NEED_HISTORY));
    }

    #[test]
    fn billboard_fft_write_and_read() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let mut fft = FftData {
            valid_bins: 512,
            ..Default::default()
        };
        for (i, bin) in fft.bins.iter_mut().enumerate().take(512) {
            *bin = i as f32;
        }

        let data = PluginSharedData::new(PluginType::Eq).with_fft(fft);
        let handle = register(id, data);

        let mut read_fft = FftData::default();
        if let Some(slot) = handle.fft_slot() {
            assert!(slot.read(&mut read_fft));
            assert_eq!(read_fft.valid_bins, 512);
            assert_eq!(read_fft.bins[0], 0.0);
            assert_eq!(read_fft.bins[511], 511.0);
        } else {
            panic!("fft_slot should be present");
        }

        let peers = discover(|_| true);
        let peer = &peers[0];
        let mut read_fft2 = FftData::default();
        if let Some(slot) = peer.fft_slot() {
            assert!(slot.read(&mut read_fft2));
            assert_eq!(read_fft2.valid_bins, 512);
        } else {
            panic!("peer fft_slot should be present");
        }

        unregister(id);
    }

    #[test]
    fn billboard_bands_write_and_read() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let mut bands = EqBands {
            len: 3,
            ..Default::default()
        };
        bands.bands[0] = EqBand {
            freq: 100.0,
            gain: 1.0,
            q: 0.7,
            on: true,
            typ: 0,
            slope: 0,
            ..Default::default()
        };
        bands.bands[1] = EqBand {
            freq: 1000.0,
            gain: -2.0,
            q: 1.2,
            on: true,
            typ: 1,
            slope: 0,
            ..Default::default()
        };
        bands.bands[2] = EqBand {
            freq: 10000.0,
            gain: 3.0,
            q: 2.0,
            on: false,
            typ: 2,
            slope: 0,
            ..Default::default()
        };

        let data = PluginSharedData::new(PluginType::Compressor).with_bands(bands);
        let handle = register(id, data);

        let mut read_bands = EqBands::default();
        if let Some(slot) = handle.bands_slot() {
            assert!(slot.read(&mut read_bands));
            assert_eq!(read_bands.len, 3);
            assert_eq!(read_bands.bands[0].freq, 100.0);
            assert_eq!(read_bands.bands[1].gain, -2.0);
            assert!(!read_bands.bands[2].on);
        } else {
            panic!("bands_slot should be present");
        }

        unregister(id);
    }

    #[test]
    fn billboard_eq_control_round_trip() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let handle = register(id, PluginSharedData::new(PluginType::Eq));
        let slot = handle.slot_index();

        let mut parameters = EqParameters {
            revision: 7,
            listen_band: 4,
            dyn_visual_band: 4,
            ..Default::default()
        };
        parameters.values[0] = -3.5;
        parameters.values[525] = 2.0;
        write_eq_commands(slot, &parameters);
        let mut commands = EqParameters::default();
        assert!(read_eq_commands(slot, &mut commands));
        assert_eq!(commands.revision, 7);
        assert_eq!(commands.values[0], -3.5);
        assert_eq!(commands.values[525], 2.0);
        assert_eq!(commands.listen_band, 4);
        assert_eq!(commands.dyn_visual_band, 4);

        write_eq_parameters(slot, &parameters);
        let mut published = EqParameters::default();
        assert!(read_eq_parameters(slot, &mut published));
        assert_eq!(published, parameters);

        let mut older = parameters;
        older.revision = 6;
        older.values[0] = 12.0;
        write_eq_parameters(slot, &older);
        assert!(read_eq_parameters(slot, &mut published));
        assert_eq!(published, parameters);

        let mut external = parameters;
        external.values[0] = -6.0;
        write_eq_parameters(slot, &external);
        assert!(read_eq_parameters(slot, &mut published));
        assert_eq!(published, external);

        let levels = EqLevels {
            input: [-12.0, -13.0],
            output: [-10.0, -11.0],
            pre_spectrum: [[-30.0; EQ_SPECTRUM_BINS]; 2],
            post_spectrum: [[-20.0; EQ_SPECTRUM_BINS]; 2],
            band_gr_db: [-2.0; 32],
        };
        write_eq_levels(slot, &levels);
        let mut published_levels = EqLevels::default();
        assert!(read_eq_levels(slot, &mut published_levels));
        assert_eq!(published_levels.input, levels.input);
        assert_eq!(published_levels.output, levels.output);
        assert_eq!(published_levels.pre_spectrum, levels.pre_spectrum);
        assert_eq!(published_levels.post_spectrum, levels.post_spectrum);
        assert_eq!(published_levels.band_gr_db, levels.band_gr_db);
        unregister(id);
    }

    #[test]
    fn billboard_plugin_control_round_trip() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let handle = register(id, PluginSharedData::new(PluginType::Gate));
        let slot = handle.slot_index();
        let parameters = PluginParameters {
            revision: 7,
            values: std::array::from_fn(|index| index as f64 + 0.5),
        };
        write_plugin_parameters(slot, &parameters);
        let mut published = PluginParameters::default();
        assert!(read_plugin_parameters(slot, &mut published));
        assert_eq!(published, parameters);

        let mut older = parameters;
        older.revision = 6;
        older.values[0] = -12.0;
        write_plugin_parameters(slot, &older);
        assert!(read_plugin_parameters(slot, &mut published));
        assert_eq!(published, parameters);

        write_plugin_commands(slot, &older);
        let mut commands = PluginParameters::default();
        assert!(read_plugin_commands(slot, &mut commands));
        assert_eq!(commands, older);
        unregister(id);
    }

    #[test]
    fn billboard_gr_write_and_read() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let mut gr = CompressorGrData {
            valid_bands: 4,
            ..Default::default()
        };
        gr.gr_db[0] = -1.5;
        gr.gr_db[1] = -3.0;
        gr.gr_db[2] = -0.5;
        gr.gr_db[3] = -6.0;

        let data = PluginSharedData::new(PluginType::Compressor).with_gr(gr);
        let handle = register(id, data);

        let mut read_gr = CompressorGrData::default();
        if let Some(slot) = handle.gr_slot() {
            assert!(slot.read(&mut read_gr));
            assert_eq!(read_gr.valid_bands, 4);
            assert_eq!(read_gr.gr_db[0], -1.5);
            assert_eq!(read_gr.gr_db[3], -6.0);
        } else {
            panic!("gr_slot should be present");
        }

        unregister(id);
    }

    #[test]
    fn billboard_history_write_and_read() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let handle = register(
            id,
            PluginSharedData::new(PluginType::Limiter).with_history(),
        );
        let slot = handle.history_slot().expect("history slot");
        slot.write(|history| {
            history.write_index = 1;
            history.write_position = 0.5;
            history.input_peaks[0][0] = 0.75;
            history.output_peaks[1][0] = 0.5;
            history.reduction[0][0] = 4.0;
        });

        let mut snapshot = PeakHistoryData::default();
        assert!(slot.read(&mut snapshot));
        assert_eq!(snapshot.write_index, 1);
        assert_eq!(snapshot.write_position, 0.5);
        assert_eq!(snapshot.input_peaks[0][0], 0.75);
        assert_eq!(snapshot.output_peaks[1][0], 0.5);
        assert_eq!(snapshot.reduction[0][0], 4.0);

        unregister(id);
    }

    #[test]
    fn billboard_data_mask_reflects_available_slots() {
        let _guard = setup();
        reset_billboard();
        let id1 = next_instance_id();
        let handle1 = register(id1, PluginSharedData::new(PluginType::Eq));
        assert!(handle1.fft_slot().is_none());
        assert!(handle1.bands_slot().is_none());

        let id2 = next_instance_id();
        let handle2 = register(
            id2,
            PluginSharedData::new(PluginType::Compressor)
                .with_fft(FftData::default())
                .with_gr(CompressorGrData::default()),
        );
        assert!(handle2.fft_slot().is_some());
        assert!(handle2.gr_slot().is_some());
        assert!(handle2.bands_slot().is_none());

        unregister(id1);
        unregister(id2);
    }

    #[test]
    fn billboard_registry_version_increments() {
        let _guard = setup();
        reset_billboard();
        let v0 = registry_version();
        let id = next_instance_id();
        register(id, PluginSharedData::new(PluginType::Limiter));
        let v1 = registry_version();
        assert!(v1 > v0);

        unregister(id);
        let v2 = registry_version();
        assert!(v2 > v1);
    }

    #[test]
    fn billboard_concurrent_reads_dont_panic() {
        let _guard = setup();
        reset_billboard();
        let id = next_instance_id();
        let data = PluginSharedData::new(PluginType::Stereo).with_fft(FftData::default());
        let handle = register(id, data);

        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..1000 {
                    if let Some(slot) = handle.fft_slot() {
                        slot.write(|fft| {
                            fft.valid_bins = (i % 512) + 1;
                            fft.bins[0] = i as f32;
                        });
                    }
                }
            });

            for _ in 0..4 {
                s.spawn(|| {
                    let mut buf = FftData::default();
                    for _ in 0..1000 {
                        if let Some(slot) = handle.fft_slot() {
                            let _ = slot.read(&mut buf);
                        }
                    }
                });
            }
        });

        unregister(id);
    }

    #[test]
    fn billboard_cross_process_simulation() {
        let _guard = setup();
        reset_billboard();

        let name = BILLBOARD_NAME.get().unwrap().clone();

        let id = next_instance_id();
        let data = PluginSharedData::new(PluginType::Stereo).with_fft(FftData::default());
        let _handle = register(id, data);

        let mapping2 = crate::common::shm::ShmMapping::open_existing(&name, BILLBOARD_SIZE)
            .expect("should open existing billboard");

        unsafe {
            let ptr = mapping2.as_ptr();
            let h = header_mut(ptr);
            assert_eq!(h.magic, BILLBOARD_MAGIC);

            let mut count = 0;
            for i in 0..MAX_SLOTS {
                let slot = &*slot_ptr(ptr, i);
                if slot.active.load(Ordering::Acquire) == 1 {
                    count += 1;
                }
            }
            assert_eq!(count, 1);
        }

        unregister(id);
    }
}
