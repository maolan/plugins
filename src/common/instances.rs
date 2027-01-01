use std::sync::Arc;

use crate::{
    common::{
        bus::{self, EqParameters, PluginParameters, PluginSharedData, PluginType},
        peak_history::PeakHistoryWidget,
        spectrum::{
            Collisions, DEFAULT_SPECTRUM_BINS, SPECTRUM_FLOOR_DB, SpectralAnalyzerWidget,
            SpectrumMarker, SpectrumThresholdCurve, display_range_bounds,
        },
    },
    compressor, deesser, eq,
    eq::params::ParamIdExt,
    gate, limiter,
};
use maolan_baseview::iced::{
    Alignment, Color, Element, Length, Theme,
    alignment::Vertical,
    widget::{
        checkbox, column, container, mouse_area, pick_list, responsive, row, scrollable, text,
    },
};
use maolan_widgets::{
    knob::Knob,
    multi_toggler::{LabelPosition, horizontal_multi_toggler},
    vertical_slider::{VerticalSlider, vertical_slider},
};

const CARD_SPECTRUM_RANGE: (f32, f32) = (-72.0, 6.0);
const MIN_CARD_WIDTH: f32 = 220.0;
const TRACK_HEIGHT: f32 = 160.0;
const CARD_SPACING: f32 = 8.0;
const TRACK_LABEL_WIDTH: f32 = 104.0;

#[derive(Debug, Clone, Copy)]
pub enum CompressorCurveKind {
    Makeup,
    Range,
    Threshold,
}

#[derive(Debug, Clone)]
pub enum Message {
    SelectInstance(u32),
    SelectInstanceBand(u32, usize),
    CreateBand(u32, f32, f32),
    DeleteBand(u32),
    SetEqBandFreqGain(u32, usize, f32, f32),
    SetEqParam(u32, usize, f32),
    DragCompressorCurve(u32, usize, CompressorCurveKind, f32),
    SetCompressorSplit(u32, usize, f32),
    ResetCompressorMakeup(u32, usize),
    SetParam(usize, f32),
    ReleaseParam(usize),
    SelectBand(usize),
    ToggleListen(usize),
    SetDisplayRange(f32),
    SetShowOriginal(bool),
    SetShowProcessed(bool),
    SetShowPreSpectrum(bool),
    SetShowPostSpectrum(bool),
    SetSpectrumFrozen(bool),
    SetTilt(f32),
    SetMatchPeer(u32),
    ApplyEqMatch,
    NoOp,
}

#[derive(Clone)]
enum ActiveParameters {
    Eq(Box<EqParameters>),
    Plugin(Box<PluginParameters>),
}

fn parameters_for_type(plugin_type: PluginType) -> ActiveParameters {
    if plugin_type == PluginType::Eq {
        let mut parameters = EqParameters::default();
        for (index, value) in parameters.values.iter_mut().enumerate() {
            *value = f64::from(definition(plugin_type, index).default);
        }
        ActiveParameters::Eq(Box::new(parameters))
    } else {
        let mut parameters = PluginParameters::default();
        for (index, value) in parameters.values.iter_mut().enumerate() {
            *value = f64::from(definition(plugin_type, index).default);
        }
        ActiveParameters::Plugin(Box::new(parameters))
    }
}

pub struct InstanceState {
    own_slot: u32,
    selected_slot: u32,
    selected_type: PluginType,
    last_registry_version: u64,
    instances: Vec<PluginSharedData>,
    parameters: ActiveParameters,
    own_eq_parameters: EqParameters,
    own_eq_levels: bus::EqLevels,
    own_parameters: PluginParameters,
    band: usize,
    display_range_db: f32,
    show_original_signal: bool,
    show_processed_signal: bool,
    show_pre_spectrum: bool,
    show_post_spectrum: bool,
    spectrum_frozen: bool,
    tilt_db_per_oct: f32,
    match_peer: Option<u32>,
    sample_rate: f32,
    gate_meter: Option<gate::dsp::GateMeter>,
}

impl InstanceState {
    pub fn new(own_slot: u32, selected_type: PluginType) -> Self {
        let parameters = parameters_for_type(selected_type);
        let own_eq_parameters = match &parameters {
            ActiveParameters::Eq(parameters) => **parameters,
            ActiveParameters::Plugin(_) => EqParameters::default(),
        };
        let own_parameters = match &parameters {
            ActiveParameters::Eq(_) => PluginParameters::default(),
            ActiveParameters::Plugin(parameters) => **parameters,
        };
        Self {
            own_slot,
            selected_slot: own_slot,
            selected_type,
            last_registry_version: 0,
            instances: Vec::new(),
            parameters,
            own_eq_parameters,
            own_eq_levels: bus::EqLevels::default(),
            own_parameters,
            band: 0,
            display_range_db: 12.0,
            show_original_signal: true,
            show_processed_signal: false,
            show_pre_spectrum: false,
            show_post_spectrum: true,
            spectrum_frozen: false,
            tilt_db_per_oct: 0.0,
            match_peer: None,
            sample_rate: 48_000.0,
            gate_meter: None,
        }
    }

    pub fn selected_slot(&self) -> u32 {
        self.selected_slot
    }

    pub fn selected_type(&self) -> PluginType {
        self.selected_type
    }

    pub fn set_band(&mut self, band: usize) {
        self.band = band;
    }

    pub fn band(&self) -> usize {
        self.band
    }

    pub fn display_range_db(&self) -> f32 {
        self.display_range_db
    }

    pub fn show_original_signal(&self) -> bool {
        self.show_original_signal
    }

    pub fn show_processed_signal(&self) -> bool {
        self.show_processed_signal
    }

    pub fn show_pre_spectrum(&self) -> bool {
        self.show_pre_spectrum
    }

    pub fn show_post_spectrum(&self) -> bool {
        self.show_post_spectrum
    }

    pub fn spectrum_frozen(&self) -> bool {
        self.spectrum_frozen
    }

    pub fn tilt_db_per_oct(&self) -> f32 {
        self.tilt_db_per_oct
    }

    pub fn match_peer(&self) -> Option<u32> {
        self.match_peer
    }

    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.sample_rate = sample_rate;
    }

    pub fn set_gate_meter(&mut self, meter: (f32, f32, gate::dsp::GateStatus)) {
        self.gate_meter = (self.selected_slot == self.own_slot
            && self.selected_type == PluginType::Gate)
            .then(|| {
                let (detector_db, gain_reduction_db, status) = meter;
                gate::dsp::GateMeter {
                    detector_db,
                    gain_reduction_db,
                    status,
                }
            });
    }

    pub fn select(&mut self, slot: u32) {
        self.selected_slot = slot;
        if let Some(instance) = self.instances.iter().find(|data| data.slot_index() == slot) {
            self.selected_type = instance.plugin_type;
        }
        self.band = 0;
        self.gate_meter = None;
        self.parameters = parameters_for_type(self.selected_type);
        self.read_selected_parameters();
    }

    pub fn refresh(&mut self) {
        let version = bus::registry_version();
        if version != self.last_registry_version {
            let previous_slot = self.selected_slot;
            let previous_type = self.selected_type;
            self.instances = bus::discover(|data| {
                matches!(
                    data.plugin_type,
                    PluginType::Eq
                        | PluginType::Compressor
                        | PluginType::Deesser
                        | PluginType::Gate
                        | PluginType::Limiter
                )
            });
            self.instances
                .sort_by_key(|data| (data.track_name(), data.slot_index()));
            self.last_registry_version = version;
            if !self
                .instances
                .iter()
                .any(|data| data.slot_index() == self.selected_slot)
            {
                self.selected_slot = self.own_slot;
            }
            if let Some(selected) = self
                .instances
                .iter()
                .find(|data| data.slot_index() == self.selected_slot)
            {
                self.selected_type = selected.plugin_type;
            }
            if self.selected_slot != previous_slot || self.selected_type != previous_type {
                self.band = 0;
                self.gate_meter = None;
                self.parameters = parameters_for_type(self.selected_type);
            }
        }
        self.read_selected_parameters();
    }

    fn read_selected_parameters(&mut self) {
        let expects_eq = self.selected_type == PluginType::Eq;
        if expects_eq != matches!(self.parameters, ActiveParameters::Eq(_)) {
            self.parameters = parameters_for_type(self.selected_type);
        }
        match &mut self.parameters {
            ActiveParameters::Eq(current) => {
                let mut next = **current;
                if bus::read_eq_parameters(self.selected_slot, &mut next)
                    && next.revision >= current.revision
                {
                    **current = next;
                }
            }
            ActiveParameters::Plugin(current) => {
                let mut next = **current;
                if bus::read_plugin_parameters(self.selected_slot, &mut next)
                    && next.revision >= current.revision
                {
                    **current = next;
                }
            }
        }
    }

    pub fn sync_own_parameters(&mut self, parameters: bus::PluginParameters) {
        if parameters.values != self.own_parameters.values {
            let mut current = PluginParameters::default();
            bus::read_plugin_parameters(self.own_slot, &mut current);
            let mut published = parameters;
            published.revision = current.revision.wrapping_add(1).max(1);
            bus::write_plugin_parameters(self.own_slot, &published);
        }
        self.own_parameters = parameters;
        if self.selected_slot == self.own_slot
            && let ActiveParameters::Plugin(current) = &mut self.parameters
        {
            current.values = parameters.values;
        }
    }

    pub fn sync_own_eq_parameters(&mut self, parameters: EqParameters, levels: bus::EqLevels) {
        if parameters.values != self.own_eq_parameters.values
            || parameters.listen_band != self.own_eq_parameters.listen_band
            || parameters.dyn_visual_band != self.own_eq_parameters.dyn_visual_band
        {
            let mut current = EqParameters::default();
            bus::read_eq_parameters(self.own_slot, &mut current);
            let mut published = parameters;
            published.revision = current.revision.wrapping_add(1).max(1);
            bus::write_eq_parameters(self.own_slot, &published);
        }
        bus::write_eq_levels(self.own_slot, &levels);
        self.own_eq_parameters = parameters;
        self.own_eq_levels = levels;
        if self.selected_slot == self.own_slot
            && let ActiveParameters::Eq(current) = &mut self.parameters
        {
            current.values = parameters.values;
            current.listen_band = parameters.listen_band;
            current.dyn_visual_band = parameters.dyn_visual_band;
        }
    }

    pub fn value(&self, index: usize) -> f64 {
        match &self.parameters {
            ActiveParameters::Eq(parameters) => parameters.values.get(index).copied(),
            ActiveParameters::Plugin(parameters) => parameters.values.get(index).copied(),
        }
        .unwrap_or_else(|| definition(self.selected_type, index).default as f64)
    }

    fn listen_band(&self) -> u32 {
        match &self.parameters {
            ActiveParameters::Eq(parameters) => parameters.listen_band,
            ActiveParameters::Plugin(_) => 32,
        }
    }

    fn toggle_listen(&mut self, band: usize) {
        if let ActiveParameters::Eq(parameters) = &mut self.parameters {
            parameters.listen_band = if parameters.listen_band == band as u32 {
                32
            } else {
                band as u32
            };
            parameters.revision = parameters.revision.wrapping_add(1).max(1);
            bus::write_eq_parameters(self.selected_slot, parameters);
            bus::write_eq_commands(self.selected_slot, parameters);
        }
    }

    fn set_value(&mut self, index: usize, value: f32) {
        match &mut self.parameters {
            ActiveParameters::Eq(parameters) => {
                if let Some(target) = parameters.values.get_mut(index) {
                    *target = f64::from(value);
                    if (201..233).contains(&index) {
                        let band = index - 201;
                        let band_type = eq::gui::BandType::from(
                            parameters.values[eq::params::ParamId::para_type(band).as_index()]
                                as u8,
                        );
                        if band_type.supports_dynamic_target() {
                            let linked = if value >= 0.5 {
                                eq::params::ParamId::para_dyn_range(band).as_index()
                            } else {
                                eq::params::ParamId::para_gain(band).as_index()
                            };
                            let source = if value >= 0.5 {
                                eq::params::ParamId::para_gain(band).as_index()
                            } else {
                                eq::params::ParamId::para_dyn_threshold(band).as_index()
                            };
                            parameters.values[linked] = if value >= 0.5 {
                                -parameters.values[source]
                            } else {
                                parameters.values[source]
                            }
                            .clamp(-24.0, 24.0);
                        }
                    }
                    parameters.revision = parameters.revision.wrapping_add(1).max(1);
                    bus::write_eq_parameters(self.selected_slot, parameters);
                    bus::write_eq_commands(self.selected_slot, parameters);
                }
            }
            ActiveParameters::Plugin(parameters) => {
                if let Some(target) = parameters.values.get_mut(index) {
                    *target = f64::from(value);
                    parameters.revision = parameters.revision.wrapping_add(1).max(1);
                    bus::write_plugin_parameters(self.selected_slot, parameters);
                    bus::write_plugin_commands(self.selected_slot, parameters);
                }
            }
        }
    }

    fn ensure_selected(&mut self, slot: u32) {
        if self.selected_slot != slot {
            self.select(slot);
        }
    }

    fn set_eq_band_freq_gain(&mut self, slot: u32, band: usize, freq: f32, gain: f32) {
        self.ensure_selected(slot);
        self.band = band.min(31);
        self.set_value(
            eq::params::ParamId::para_freq(self.band).as_index(),
            freq.clamp(20.0, 20_000.0),
        );
        let dynamic = self.value(eq::params::ParamId::para_dyn(self.band).as_index()) >= 0.5
            && eq::gui::BandType::from(
                self.value(eq::params::ParamId::para_type(self.band).as_index()) as u8,
            )
            .supports_dynamic_target();
        let target = if dynamic {
            eq::params::ParamId::para_dyn_threshold(self.band)
        } else {
            eq::params::ParamId::para_gain(self.band)
        };
        self.set_value(target.as_index(), gain.clamp(-24.0, 24.0));
    }

    fn drag_compressor_curve(
        &mut self,
        slot: u32,
        band: usize,
        kind: CompressorCurveKind,
        delta_db: f32,
    ) {
        self.ensure_selected(slot);
        self.band = band.min(compressor::dsp::MAX_BANDS - 1);
        let id = match kind {
            CompressorCurveKind::Makeup => compressor::params::ParamId::band_makeup(self.band),
            CompressorCurveKind::Range => compressor::params::ParamId::band_range(self.band),
            CompressorCurveKind::Threshold => {
                compressor::params::ParamId::band_threshold(self.band)
            }
        };
        let index = id.as_index();
        let definition = definition(self.selected_type, index);
        let value = (self.value(index) + f64::from(delta_db))
            .clamp(f64::from(definition.min), f64::from(definition.max));
        self.set_value(index, value as f32);
    }

    fn create_band(&mut self, slot: u32, freq: f32, gain: f32) {
        self.select(slot);
        match self.selected_type {
            PluginType::Eq => {
                let Some(band) = (0..32)
                    .find(|&band| self.value(eq::params::ParamId::para_on(band).as_index()) < 0.5)
                else {
                    return;
                };
                let gain = gain.clamp(-24.0, 24.0);
                let q = if gain >= 0.0 {
                    1.0 + (gain / 24.0) * 2.0
                } else {
                    1.0 + (gain.abs() / 24.0) * 9.0
                };
                for (id, value) in [
                    (eq::params::ParamId::para_dyn(band), 0.0),
                    (eq::params::ParamId::para_type(band), 1.0),
                    (eq::params::ParamId::para_on(band), 1.0),
                    (
                        eq::params::ParamId::para_freq(band),
                        freq.clamp(20.0, 20_000.0),
                    ),
                    (eq::params::ParamId::para_gain(band), gain),
                    (eq::params::ParamId::para_q(band), q),
                ] {
                    self.set_value(id.as_index(), value);
                }
                self.band = band;
            }
            PluginType::Compressor => {
                let band_count =
                    self.value(compressor::params::ParamId::BandCount.as_index())
                        .round()
                        .clamp(1.0, compressor::dsp::MAX_BANDS as f64) as usize;
                if band_count >= compressor::dsp::MAX_BANDS {
                    return;
                }
                let freq = freq.clamp(20.0, 20_000.0);
                let mut splits: Vec<f32> = (0..band_count.saturating_sub(1))
                    .map(|index| {
                        self.value(compressor::params::ParamId::split(index).as_index()) as f32
                    })
                    .collect();
                splits.push(freq);
                splits.sort_by(f32::total_cmp);
                for (index, split) in splits.iter().copied().enumerate() {
                    self.set_value(compressor::params::ParamId::split(index).as_index(), split);
                }
                self.set_value(
                    compressor::params::ParamId::BandCount.as_index(),
                    (band_count + 1) as f32,
                );
                if band_count + 1 > 4 {
                    self.set_value(compressor::params::ParamId::Topology.as_index(), 1.0);
                }
                self.band = splits
                    .iter()
                    .position(|split| (*split - freq).abs() < 1.0)
                    .map(|index| index + 1)
                    .unwrap_or(band_count)
                    .min(compressor::dsp::MAX_BANDS - 1);
            }
            _ => {}
        }
    }

    fn delete_compressor_band(&mut self, slot: u32) {
        self.ensure_selected(slot);
        if self.selected_type != PluginType::Compressor {
            return;
        }
        let band_count = self
            .value(compressor::params::ParamId::BandCount.as_index())
            .round()
            .clamp(1.0, compressor::dsp::MAX_BANDS as f64) as usize;
        if band_count <= 1 {
            return;
        }
        let deleted = self.band.min(band_count - 1);
        let new_count = band_count - 1;
        let mut splits: Vec<f32> = (0..band_count - 1)
            .map(|index| self.value(compressor::params::ParamId::split(index).as_index()) as f32)
            .collect();
        splits.sort_by(f32::total_cmp);
        if deleted < splits.len() {
            splits.remove(deleted);
        } else {
            splits.pop();
        }
        let mut changes: Vec<(usize, f32)> = splits
            .iter()
            .copied()
            .enumerate()
            .map(|(index, split)| (compressor::params::ParamId::split(index).as_index(), split))
            .collect();
        for band in deleted..new_count {
            let source = band + 1;
            for (index, id) in compressor::gui::band_param_ids(band)
                .into_iter()
                .enumerate()
            {
                let value = if source < band_count {
                    self.value(compressor::gui::band_param_ids(source)[index].as_index()) as f32
                } else {
                    definition(PluginType::Compressor, id.as_index()).default
                };
                changes.push((id.as_index(), value));
            }
        }
        changes.push((
            compressor::params::ParamId::BandCount.as_index(),
            new_count as f32,
        ));
        for (index, value) in changes {
            self.set_value(index, value);
        }
        self.band = deleted.min(new_count - 1);
    }

    fn apply_eq_match(&mut self) {
        if self.selected_type != PluginType::Eq {
            return;
        }
        let Some(peer_slot) = self.match_peer else {
            return;
        };
        let Some(peer) = self
            .instances
            .iter()
            .find(|data| data.slot_index() == peer_slot)
            .copied()
        else {
            return;
        };
        let Some(slot) = peer.fft_slot() else {
            return;
        };
        let mut fft = bus::FftData::default();
        if !slot.read(&mut fft) || fft.valid_bins == 0 {
            return;
        }
        let mut levels = bus::EqLevels::default();
        if !bus::read_eq_levels(self.selected_slot, &mut levels) {
            return;
        }
        let mut diff = [0.0_f32; eq::plugin::SPECTRUM_BINS];
        for (index, value) in diff.iter_mut().enumerate() {
            let peer_db = if index < fft.valid_bins {
                fft.bins[index]
            } else {
                -90.0
            };
            let own_db = levels.pre_spectrum[0][index].max(levels.pre_spectrum[1][index]);
            *value = if peer_db > -70.0 && own_db > -70.0 {
                (peer_db - own_db).clamp(-30.0, 30.0)
            } else {
                0.0
            };
        }
        let fitted = eq::gui::fit_match_bands(&diff, self.sample_rate);
        for (shape, freq, gain, q, slope) in fitted {
            for band in 0..32 {
                if self.value(eq::params::ParamId::para_on(band).as_index()) >= 0.5 {
                    continue;
                }
                for (id, value) in [
                    (eq::params::ParamId::para_on(band), 1.0),
                    (eq::params::ParamId::para_freq(band), freq),
                    (eq::params::ParamId::para_gain(band), gain),
                    (eq::params::ParamId::para_q(band), q),
                    (eq::params::ParamId::para_type(band), f32::from(shape)),
                    (eq::params::ParamId::para_slope(band), f32::from(slope)),
                ] {
                    self.set_value(id.as_index(), value);
                }
                self.band = band;
                break;
            }
        }
    }
}

#[derive(Clone)]
struct InstanceCard {
    slot: u32,
    plugin_type: PluginType,
    selected: bool,
    selected_band: usize,
    collisions: Collisions,
    spectrum: Box<[[f32; DEFAULT_SPECTRUM_BINS]; 2]>,
    eq_canvas: Option<Box<eq::gui::EqResponseCanvas>>,
    compressor_curves: Option<compressor::gui::ThresholdCurvePoints>,
    history: Option<(Box<bus::PeakHistoryData>, bool)>,
}

#[derive(Clone)]
struct TrackCards {
    name: String,
    cards: Vec<InstanceCard>,
    selected: bool,
}

fn compressor_curve_points(
    parameters: &PluginParameters,
    gain_reduction: bus::CompressorGrData,
    sample_rate: f32,
) -> compressor::gui::ThresholdCurvePoints {
    let band_count = (parameters.values[compressor::params::ParamId::BandCount.as_index()].round()
        as usize)
        .clamp(1, compressor::dsp::MAX_BANDS);
    let splits = (0..band_count.saturating_sub(1))
        .map(|index| parameters.values[compressor::params::ParamId::split(index).as_index()] as f32)
        .collect();
    compressor::gui::threshold_curve_points(&compressor::gui::ThresholdCurveParams {
        splits,
        band_count,
        input_gain_db: parameters.values[compressor::params::ParamId::InputGain.as_index()] as f32,
        sc_boost: parameters.values[compressor::params::ParamId::ScBoost.as_index()].round() as u32,
        sample_rate,
        thresholds: std::array::from_fn(|band| {
            parameters.values[compressor::params::ParamId::band_threshold(band).as_index()] as f32
        }),
        ranges: std::array::from_fn(|band| {
            parameters.values[compressor::params::ParamId::band_range(band).as_index()] as f32
        }),
        gains: std::array::from_fn(|band| {
            parameters.values[compressor::params::ParamId::band_makeup(band).as_index()] as f32
        }),
        gain_reduction_db: std::array::from_fn(|band| {
            if band < gain_reduction.valid_bands.min(gain_reduction.gr_db.len()) {
                gain_reduction.gr_db[band]
            } else {
                0.0
            }
        }),
        selected_band: None,
    })
}

fn resample_spectrum(source: &[f32], output: &mut [f32]) {
    let Some((&first, rest)) = source.split_first() else {
        return;
    };
    if rest.is_empty() {
        output.fill(first);
        return;
    }
    if output.len() < 2 {
        output.fill(first);
        return;
    }

    let scale = (source.len() - 1) as f32 / (output.len() - 1) as f32;
    for (index, bin) in output.iter_mut().enumerate() {
        let position = index as f32 * scale;
        let lower = position as usize;
        let upper = (lower + 1).min(source.len() - 1);
        let fraction = position - lower as f32;
        *bin = source[lower] + (source[upper] - source[lower]) * fraction;
    }
}

fn instance_card(state: &InstanceState, data: &PluginSharedData) -> InstanceCard {
    let mut spectrum = Box::new([[-90.0; DEFAULT_SPECTRUM_BINS]; 2]);
    if let Some(slot) = data.fft_slot() {
        let mut fft = bus::FftData::default();
        if slot.read(&mut fft) {
            let count = fft.valid_bins.min(fft.bins.len());
            if count > 0 {
                resample_spectrum(&fft.bins[..count], &mut spectrum[0]);
            }
        }
    }
    let own = data.slot_index() == state.own_slot;
    let eq_canvas = (data.plugin_type == PluginType::Eq).then(|| {
        let mut parameters = EqParameters::default();
        let mut levels = bus::EqLevels::default();
        let available = if own {
            parameters = state.own_eq_parameters;
            levels = state.own_eq_levels;
            true
        } else {
            bus::read_eq_parameters(data.slot_index(), &mut parameters)
                & bus::read_eq_levels(data.slot_index(), &mut levels)
        };
        available.then(|| {
            Box::new(eq::gui::passive_response_canvas(
                data.slot_index(),
                &parameters,
                &levels,
                eq::gui::PassiveResponseDisplay {
                    show_pre: state.show_pre_spectrum,
                    show_post: state.show_post_spectrum,
                    tilt: state.tilt_db_per_oct,
                    display_range_db: state.display_range_db,
                    sample_rate: state.sample_rate,
                },
            ))
        })
    });
    let compressor_curves = (data.plugin_type == PluginType::Compressor).then(|| {
        let mut parameters = PluginParameters::default();
        let available = if own {
            parameters = state.own_parameters;
            true
        } else {
            bus::read_plugin_parameters(data.slot_index(), &mut parameters)
        };
        let mut gain_reduction = bus::CompressorGrData::default();
        if let Some(slot) = data.gr_slot() {
            slot.read(&mut gain_reduction);
        }
        available.then(|| compressor_curve_points(&parameters, gain_reduction, state.sample_rate))
    });
    let history = if matches!(
        data.plugin_type,
        PluginType::Gate | PluginType::Deesser | PluginType::Limiter
    ) {
        let mut snapshot = bus::PeakHistoryData::default();
        data.history_slot().and_then(|slot| {
            if !slot.read(&mut snapshot) {
                return None;
            }
            let mut parameters = PluginParameters::default();
            bus::read_plugin_parameters(data.slot_index(), &mut parameters);
            let channels = match data.plugin_type {
                PluginType::Gate => parameters.values[gate::params::ParamId::Channels.as_index()],
                PluginType::Deesser => {
                    parameters.values[deesser::params::ParamId::Channels.as_index()]
                }
                PluginType::Limiter => {
                    parameters.values[limiter::params::ParamId::Channels.as_index()]
                }
                _ => 2.0,
            };
            Some((Box::new(snapshot), channels >= 1.5))
        })
    } else {
        None
    };
    InstanceCard {
        slot: data.slot_index(),
        plugin_type: data.plugin_type,
        selected: data.slot_index() == state.selected_slot,
        selected_band: state.band,
        collisions: Collisions::default(),
        spectrum,
        eq_canvas: eq_canvas.flatten(),
        compressor_curves: compressor_curves.flatten(),
        history,
    }
}

fn plugin_type_name(plugin_type: PluginType) -> &'static str {
    match plugin_type {
        PluginType::Eq => "EQ",
        PluginType::Compressor => "Compressor",
        PluginType::Deesser => "DeEsser",
        PluginType::Gate => "Gate",
        PluginType::Limiter => "Limiter",
        _ => "Plugin",
    }
}

struct CompressorCurveStyle {
    color: Color,
    selected_color: Color,
    selected: bool,
    selected_band: Option<usize>,
}

fn compressor_curve(
    slot: u32,
    kind: CompressorCurveKind,
    points: Vec<(f32, f32)>,
    style: CompressorCurveStyle,
    band_splits: Vec<f32>,
) -> SpectrumThresholdCurve<Message> {
    let select_splits = band_splits.clone();
    let drag_splits = band_splits.clone();
    let reset_splits = band_splits.clone();
    SpectrumThresholdCurve {
        points,
        selected: style.selected,
        color: Some(style.color),
        selected_color: Some(style.selected_color),
        width: 1.0,
        selected_width: 1.75,
        selected_band: style.selected_band,
        band_splits,
        on_select: None,
        on_select_at: Some(Arc::new(move |freq| {
            Message::SelectInstanceBand(
                slot,
                compressor::gui::band_for_freq(freq, &select_splits)
                    .min(compressor::dsp::MAX_BANDS - 1),
            )
        })),
        on_drag_db: None,
        on_drag_db_at: Some(Arc::new(move |freq, delta_db| {
            Message::DragCompressorCurve(
                slot,
                compressor::gui::band_for_freq(freq, &drag_splits)
                    .min(compressor::dsp::MAX_BANDS - 1),
                kind,
                delta_db,
            )
        })),
        on_double_click_at: matches!(kind, CompressorCurveKind::Makeup).then(|| {
            Arc::new(move |freq| {
                Message::ResetCompressorMakeup(
                    slot,
                    compressor::gui::band_for_freq(freq, &reset_splits)
                        .min(compressor::dsp::MAX_BANDS - 1),
                )
            }) as Arc<dyn Fn(f32) -> Message + Send + Sync>
        }),
        on_release: None,
        on_release_at: None,
        on_middle_select_at: None,
        on_middle_drag_db_at: None,
        on_middle_release_at: None,
        on_right_select_at: None,
        on_right_drag_db_at: None,
        on_right_release_at: None,
    }
}

fn instance_card_view(
    card: &InstanceCard,
    width: f32,
    display_range_db: f32,
    show_original: bool,
    show_processed: bool,
) -> Element<'static, Message> {
    let slot = card.slot;
    let graph = if let Some(canvas) = &card.eq_canvas {
        eq::gui::eq_response_graph(canvas.as_ref().clone()).map(move |message| match message {
            eq::gui::Message::CreateBand(freq, gain) => Message::CreateBand(slot, freq, gain),
            eq::gui::Message::SelectBand(band) => Message::SelectInstanceBand(slot, band),
            eq::gui::Message::SetBandFreqGain(band, freq, gain) => {
                Message::SetEqBandFreqGain(slot, band, freq, gain)
            }
            eq::gui::Message::SetParamImmediate(id, value)
            | eq::gui::Message::SetParam(id, value) => {
                Message::SetEqParam(slot, id.as_index(), value)
            }
            eq::gui::Message::SetBandDynamicTarget(band, value) => Message::SetEqParam(
                slot,
                eq::params::ParamId::para_dyn_threshold(band).as_index(),
                value,
            ),
            eq::gui::Message::DeselectBand => Message::SelectInstance(slot),
            eq::gui::Message::ToggleBandSelection(band) | eq::gui::Message::ToggleListen(band) => {
                Message::SelectInstanceBand(slot, band)
            }
            _ => Message::NoOp,
        })
    } else if let Some((history, stereo)) = &card.history {
        let write_position = history.write_position;
        PeakHistoryWidget::new(
            Arc::new(*history.as_ref()),
            write_position,
            show_original,
            show_processed,
            *stereo,
        )
        .view()
    } else {
        let (min_curve_db, max_curve_db) = display_range_bounds(display_range_db);
        let mut graph =
            SpectralAnalyzerWidget::<Message, DEFAULT_SPECTRUM_BINS>::new(*card.spectrum, false)
                .with_db_labels(false)
                .with_db_range(CARD_SPECTRUM_RANGE.0, CARD_SPECTRUM_RANGE.1)
                .with_curve_db_range(min_curve_db, max_curve_db);
        graph.collisions = card.collisions.clone();
        let graph = if let Some(curves) = &card.compressor_curves {
            let selected_band = card.selected.then_some(card.selected_band);
            graph
                .with_spectrum_markers(
                    curves
                        .splits
                        .iter()
                        .enumerate()
                        .map(|(index, split)| {
                            SpectrumMarker::draggable(
                                *split,
                                move |freq| Message::SetCompressorSplit(slot, index, freq),
                                Message::NoOp,
                            )
                        })
                        .collect(),
                )
                .with_threshold_curves(vec![
                    compressor_curve(
                        slot,
                        CompressorCurveKind::Makeup,
                        curves.gain.clone(),
                        CompressorCurveStyle {
                            color: Color::from_rgba(0.90, 0.93, 0.96, 0.90),
                            selected_color: Color::from_rgba(0.90, 0.93, 0.96, 0.96),
                            selected: card.selected,
                            selected_band,
                        },
                        curves.splits.clone(),
                    ),
                    compressor_curve(
                        slot,
                        CompressorCurveKind::Range,
                        curves.range.clone(),
                        CompressorCurveStyle {
                            color: Color::from_rgba(1.0, 0.83, 0.10, 0.30),
                            selected_color: Color::from_rgba(1.0, 0.83, 0.10, 0.44),
                            selected: card.selected,
                            selected_band,
                        },
                        curves.splits.clone(),
                    ),
                    compressor_curve(
                        slot,
                        CompressorCurveKind::Threshold,
                        curves.threshold.clone(),
                        CompressorCurveStyle {
                            color: Color::from_rgba(0.18, 0.76, 0.95, 0.34),
                            selected_color: Color::from_rgba(0.18, 0.76, 0.95, 0.52),
                            selected: card.selected,
                            selected_band,
                        },
                        curves.splits.clone(),
                    ),
                ])
        } else {
            graph
        };

        match card.plugin_type {
            PluginType::Eq => graph.on_double_click(move |freq, db| {
                Message::CreateBand(slot, freq, db.clamp(-24.0, 24.0))
            }),
            PluginType::Compressor => graph
                .on_double_click(move |freq, _db| Message::CreateBand(slot, freq, 0.0))
                .on_delete(Message::DeleteBand(slot)),
            _ => graph,
        }
        .view_fill()
    };
    let selected = card.selected;
    let content = container(
        column![text(plugin_type_name(card.plugin_type)).size(11), graph]
            .spacing(2)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .padding(5)
    .width(Length::Fixed(width))
    .height(Length::Fill)
    .style(move |_theme: &Theme| container::Style {
        background: Some(
            if selected {
                Color::from_rgb(0.16, 0.16, 0.18)
            } else {
                Color::from_rgb(0.11, 0.11, 0.12)
            }
            .into(),
        ),
        ..container::Style::default()
    });
    mouse_area(content)
        .on_press(Message::SelectInstance(card.slot))
        .into()
}

fn magnitude(db: f32, zero: f32) -> f32 {
    if db.is_finite() && db > SPECTRUM_FLOOR_DB {
        10.0_f32.powf((db - zero) / 20.0)
    } else {
        0.0
    }
}

fn collision_alpha(sum: f32, own: f32) -> f32 {
    if sum <= 1.0 || own <= 1.0 {
        return 0.0;
    }
    // Fade in from this card's zero line even when other instances are loud.
    0.25 * ((1.0 - own.recip()) * (1.0 - sum.recip())).sqrt()
}

fn mark_collisions(tracks: &mut [TrackCards], range: f32) {
    let graph_zero = crate::common::spectrum::spectrum_zero_db(range, CARD_SPECTRUM_RANGE);
    let mut totals = [0.0; DEFAULT_SPECTRUM_BINS];
    let mut spectra = Vec::new();
    for card in tracks.iter_mut().flat_map(|track| &mut track.cards) {
        if !matches!(card.plugin_type, PluginType::Eq | PluginType::Compressor) {
            continue;
        }
        let (bins, zero) = card.eq_canvas.as_ref().map_or_else(
            || (card.spectrum[0], graph_zero),
            |canvas| canvas.collision_spectrum(),
        );
        let levels = bins.map(|db| magnitude(db, zero));
        for (total, level) in totals.iter_mut().zip(levels) {
            *total += level;
        }
        spectra.push((card, levels));
    }
    for (card, mut levels) in spectra {
        for (level, total) in levels.iter_mut().zip(totals) {
            *level = collision_alpha(total, *level);
        }
        let collisions = Collisions::new(&levels);
        if let Some(canvas) = &mut card.eq_canvas {
            canvas.collisions = collisions;
        } else {
            card.collisions = collisions;
        }
    }
}

fn tracks_view(state: &InstanceState) -> Element<'static, Message> {
    let mut tracks: Vec<TrackCards> = Vec::new();
    for data in &state.instances {
        let name = data.track_name();
        if tracks.last().map(|track| &track.name) != Some(&name) {
            tracks.push(TrackCards {
                name,
                cards: Vec::new(),
                selected: false,
            });
        }
        if let Some(track) = tracks.last_mut() {
            let card = instance_card(state, data);
            track.selected |= card.selected;
            track.cards.push(card);
        }
    }
    mark_collisions(&mut tracks, state.display_range_db);
    let display_range_db = state.display_range_db;
    let show_original = state.show_original_signal;
    let show_processed = state.show_processed_signal;
    responsive(move |size| {
        let cards_width = (size.width - TRACK_LABEL_WIDTH - CARD_SPACING).max(0.0);
        let mut entries = column![].spacing(CARD_SPACING);
        if tracks.is_empty() {
            entries = entries.push(text("No plug-in instances discovered").size(12));
        }
        for track in &tracks {
            let card_width = if track.cards.is_empty() {
                MIN_CARD_WIDTH
            } else {
                ((cards_width - CARD_SPACING * track.cards.len().saturating_sub(1) as f32)
                    / track.cards.len() as f32)
                    .max(MIN_CARD_WIDTH)
            };
            let mut cards = row![].spacing(CARD_SPACING);
            for card in &track.cards {
                cards = cards.push(instance_card_view(
                    card,
                    card_width,
                    display_range_db,
                    show_original,
                    show_processed,
                ));
            }
            let cards = scrollable(cards.height(Length::Fixed(TRACK_HEIGHT)))
                .direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new(),
                ))
                .width(Length::Fill)
                .height(Length::Fixed(TRACK_HEIGHT));
            let track_name = if track.name.is_empty() {
                "Untitled Track"
            } else {
                &track.name
            };
            let selected = track.selected;
            let label = container(
                column![
                    text(track_name.to_string()).size(12),
                    text(format!("{} plug-ins", track.cards.len())).size(10),
                ]
                .spacing(4),
            )
            .width(Length::Fixed(TRACK_LABEL_WIDTH))
            .height(Length::Fixed(TRACK_HEIGHT))
            .padding(6)
            .align_y(Vertical::Center)
            .style(move |_theme: &Theme| container::Style {
                background: Some(
                    if selected {
                        Color::from_rgb(0.15, 0.15, 0.17)
                    } else {
                        Color::from_rgb(0.09, 0.09, 0.10)
                    }
                    .into(),
                ),
                ..container::Style::default()
            });
            let label: Element<'static, Message> = if let Some(first) = track.cards.first() {
                mouse_area(label)
                    .on_press(Message::SelectInstance(first.slot))
                    .into()
            } else {
                label.into()
            };
            entries = entries.push(
                row![label, cards]
                    .spacing(CARD_SPACING)
                    .height(Length::Fixed(TRACK_HEIGHT)),
            );
        }
        scrollable(entries).height(Length::Fill).into()
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

struct Definition {
    name: &'static str,
    min: f32,
    max: f32,
    default: f32,
    step: f32,
    unit: &'static str,
}

fn definition(plugin_type: PluginType, index: usize) -> Definition {
    let (name, min, max, default, step) = match plugin_type {
        PluginType::Eq => eq::params::PARAMS
            .get(index)
            .map_or(("Parameter", 0.0, 1.0, 0.0, 0.01), |param| {
                (param.name, param.min, param.max, param.default, param.step)
            }),
        PluginType::Compressor => compressor::params::PARAMS
            .get(index)
            .map_or(("Parameter", 0.0, 1.0, 0.0, 0.01), |param| {
                (param.name, param.min, param.max, param.default, param.step)
            }),
        PluginType::Deesser => deesser::params::PARAMS
            .get(index)
            .map_or(("Parameter", 0.0, 1.0, 0.0, 0.01), |param| {
                (param.name, param.min, param.max, param.default, param.step)
            }),
        PluginType::Gate => gate::params::PARAMS
            .get(index)
            .map_or(("Parameter", 0.0, 1.0, 0.0, 0.01), |param| {
                (param.name, param.min, param.max, param.default, param.step)
            }),
        PluginType::Limiter => limiter::params::PARAMS
            .get(index)
            .map_or(("Parameter", 0.0, 1.0, 0.0, 0.01), |param| {
                (param.name, param.min, param.max, param.default, param.step)
            }),
        _ => ("Parameter", 0.0, 1.0, 0.0, 0.01),
    };
    let unit = if name.contains("Gain")
        || name.contains("Threshold")
        || name.contains("Range")
        || name.contains("Hysteresis")
        || name.contains("Ceiling")
    {
        "dB"
    } else if name.contains("Attack")
        || name.contains("Release")
        || name.contains("Hold")
        || name.contains("Lookahead")
    {
        "ms"
    } else if name.contains("Freq")
        || name.contains("Split")
        || name.contains("HPF")
        || name.contains("LPF")
    {
        "Hz"
    } else if name.contains("Ratio") {
        ":1"
    } else if name.contains("Link") || name.contains("Window") {
        "%"
    } else {
        ""
    };
    Definition {
        name,
        min: min as f32,
        max: max as f32,
        default: default as f32,
        step: step as f32,
        unit,
    }
}

fn param_knob(state: &InstanceState, index: usize) -> Element<'static, Message> {
    labeled_param_knob(state, index, definition(state.selected_type, index).name)
}

fn labeled_param_knob(
    state: &InstanceState,
    index: usize,
    label: &str,
) -> Element<'static, Message> {
    let definition = definition(state.selected_type, index);
    let value = state.value(index) as f32;
    maolan_widgets::knob::knob(
        Knob {
            label: label.to_string(),
            value,
            range: definition.min..=definition.max,
            default: definition.default,
            step: definition.step,
            value_text: if definition.unit.is_empty() {
                format!("{value:.2}")
            } else {
                format!("{value:.1} {}", definition.unit)
            },
            assigned: false,
        },
        move |value| Message::SetParam(index, value),
        Message::ReleaseParam(index),
    )
}

fn channels_toggle(state: &InstanceState, index: usize) -> Element<'static, Message> {
    let channels = (state.value(index).round() as usize).clamp(1, 2);
    column![
        text("Channels").size(11),
        horizontal_multi_toggler(["Mono", "Stereo"], channels - 1, move |selected| {
            Message::SetParam(index, selected as f32 + 1.0)
        })
        .label_position(LabelPosition::Below),
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .into()
}

fn bool_toggle(
    state: &InstanceState,
    index: usize,
    label: &'static str,
    values: [&'static str; 2],
) -> Element<'static, Message> {
    let selected = usize::from(state.value(index) >= 0.5);
    column![
        text(label).size(11),
        horizontal_multi_toggler(values, selected, move |selected| {
            Message::SetParam(index, selected as f32)
        })
        .label_position(LabelPosition::Below),
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .into()
}

fn enum_control(
    state: &InstanceState,
    index: usize,
    label: &'static str,
    values: &'static [&'static str],
) -> Element<'static, Message> {
    let selected = (state.value(index).round() as usize).min(values.len().saturating_sub(1));
    column![
        text(label).size(11),
        pick_list(values.to_vec(), Some(values[selected]), move |value| {
            let selected = values.iter().position(|item| *item == value).unwrap_or(0);
            Message::SetParam(index, selected as f32)
        })
        .width(Length::Fixed(110.0)),
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .into()
}

fn limiter_oversampling_control(state: &InstanceState) -> Element<'static, Message> {
    let index = limiter::params::ParamId::Oversampling.as_index();
    let selected = (state.value(index).round() as usize).clamp(0, 3);
    column![
        text("True Peak").size(11),
        horizontal_multi_toggler(["Off", "2x", "4x", "8x"], selected, move |selected| {
            Message::SetParam(index, selected as f32)
        })
        .label_position(LabelPosition::Below),
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .into()
}

fn band_selector(state: &InstanceState, count: usize) -> Element<'static, Message> {
    pick_list(
        (0..count.max(1)).collect::<Vec<_>>(),
        Some(state.band.min(count.saturating_sub(1))),
        Message::SelectBand,
    )
    .width(Length::Fixed(70.0))
    .into()
}

fn display_range_control(state: &InstanceState) -> Element<'static, Message> {
    column![
        text("Range").size(11),
        pick_list(
            vec![3.0_f32, 6.0, 12.0, 30.0],
            Some(state.display_range_db),
            Message::SetDisplayRange,
        )
        .width(Length::Fixed(70.0)),
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .into()
}

fn history_toggles(state: &InstanceState) -> Element<'static, Message> {
    row![
        checkbox(state.show_original_signal)
            .label("Original")
            .on_toggle(Message::SetShowOriginal),
        checkbox(state.show_processed_signal)
            .label("Processed")
            .on_toggle(Message::SetShowProcessed),
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .into()
}

fn gate_meter_controls(state: &InstanceState) -> Element<'static, Message> {
    let (detector, reduction, status) = state.gate_meter.map_or_else(
        || ("—".to_string(), "—".to_string(), "—"),
        |meter| {
            let detector = if meter.detector_db <= -200.0 {
                "-inf dB".to_string()
            } else {
                format!("{:.1} dB", meter.detector_db)
            };
            let status = match meter.status {
                gate::dsp::GateStatus::Closed => "Closed",
                gate::dsp::GateStatus::Holding => "Holding",
                gate::dsp::GateStatus::Open => "Open",
            };
            (
                detector,
                format!("{:.1} dB", meter.gain_reduction_db),
                status,
            )
        },
    );
    let monitor = state.value(gate::params::ParamId::Monitor.as_index()) >= 0.5;
    row![
        history_toggles(state),
        text(format!("Detector: {detector}")),
        text(format!("Reduction: {reduction}")),
        text(format!("State: {status}")),
        text(if monitor {
            "Monitoring key"
        } else {
            "Main output"
        }),
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .into()
}

fn io_gain_indices(plugin_type: PluginType) -> (usize, usize) {
    match plugin_type {
        PluginType::Eq => (
            eq::params::ParamId::InputGain.as_index(),
            eq::params::ParamId::OutputGain.as_index(),
        ),
        PluginType::Compressor => (
            compressor::params::ParamId::InputGain.as_index(),
            compressor::params::ParamId::OutputGain.as_index(),
        ),
        PluginType::Deesser => (
            deesser::params::ParamId::InputGain.as_index(),
            deesser::params::ParamId::OutputGain.as_index(),
        ),
        PluginType::Gate => (
            gate::params::ParamId::InputGain.as_index(),
            gate::params::ParamId::OutputGain.as_index(),
        ),
        PluginType::Limiter => (
            limiter::params::ParamId::Boost.as_index(),
            limiter::params::ParamId::OutputGain.as_index(),
        ),
        _ => (0, 0),
    }
}

fn gain_slider(state: &InstanceState, index: usize) -> Element<'static, Message> {
    let definition = definition(state.selected_type, index);
    let value = state.value(index) as f32;
    vertical_slider(
        VerticalSlider {
            value,
            range: definition.min..=definition.max,
            default: definition.default,
            step: 0.1,
            value_text: format!("{value:.1} dB"),
        },
        move |value| Message::SetParam(index, value),
        Message::ReleaseParam(index),
    )
}

pub fn input_gain_slider(state: &InstanceState) -> Element<'static, Message> {
    gain_slider(state, io_gain_indices(state.selected_type).0)
}

pub fn output_gain_slider(state: &InstanceState) -> Element<'static, Message> {
    gain_slider(state, io_gain_indices(state.selected_type).1)
}

pub fn eq_controls(state: &InstanceState) -> Element<'static, Message> {
    let band = state.band.min(31);
    let band_type =
        eq::gui::BandType::from(state.value(eq::params::ParamId::para_type(band).as_index()) as u8);
    let placement = match eq::gui::Placement::from(
        state.value(eq::params::ParamId::para_placement(band).as_index()) as u8,
    ) {
        eq::gui::Placement::Left | eq::gui::Placement::Right => eq::gui::Placement::Stereo,
        placement => placement,
    };
    let slope =
        eq::gui::Slope::from(state.value(eq::params::ParamId::para_slope(band).as_index()) as u8);
    let source = if state.value(eq::params::ParamId::para_dyn_source(band).as_index()) >= 0.5 {
        eq::gui::DynSource::External
    } else {
        eq::gui::DynSource::Internal
    };
    let peer_slots: Vec<u32> = state
        .instances
        .iter()
        .filter(|data| {
            data.plugin_type == PluginType::Eq && data.slot_index() != state.selected_slot
        })
        .map(PluginSharedData::slot_index)
        .collect();
    let display_controls = row![
        checkbox(state.show_pre_spectrum)
            .label("Pre")
            .on_toggle(Message::SetShowPreSpectrum),
        checkbox(state.show_post_spectrum)
            .label("Post")
            .on_toggle(Message::SetShowPostSpectrum),
        checkbox(state.spectrum_frozen)
            .label("Freeze")
            .on_toggle(Message::SetSpectrumFrozen),
        text("Range").size(11),
        pick_list(
            vec![3.0_f32, 6.0, 12.0, 30.0],
            Some(state.display_range_db),
            Message::SetDisplayRange,
        )
        .width(Length::Fixed(70.0)),
        text("Tilt").size(11),
        pick_list(
            vec![0.0_f32, 4.5],
            Some(state.tilt_db_per_oct),
            Message::SetTilt,
        )
        .width(Length::Fixed(70.0)),
        text("Match").size(11),
        pick_list(peer_slots, state.match_peer, Message::SetMatchPeer)
            .placeholder("EQ instance")
            .width(Length::Fixed(110.0)),
        maolan_baseview::iced::widget::button("Apply").on_press(Message::ApplyEqMatch),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    let globals = row![
        band_selector(state, 32),
        channels_toggle(state, eq::params::ParamId::Channels.as_index()),
        enum_control(
            state,
            eq::params::ParamId::ProcessingMode.as_index(),
            "Mode",
            &["Zero Latency", "Natural Phase", "Linear Phase"],
        ),
        enum_control(
            state,
            eq::params::ParamId::Character.as_index(),
            "Character",
            &["Clean", "Gentle", "Warm"],
        ),
        bool_toggle(
            state,
            eq::params::ParamId::AutoGain.as_index(),
            "Auto Gain",
            ["Off", "On"],
        ),
        param_knob(state, eq::params::ParamId::GainScale.as_index()),
        bool_toggle(
            state,
            eq::params::ParamId::PhaseInvert.as_index(),
            "Phase",
            ["Off", "On"],
        ),
        bool_toggle(
            state,
            eq::params::ParamId::Bypass.as_index(),
            "Bypass",
            ["Off", "On"],
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let mut band_controls = row![
        pick_list(
            eq::gui::BandType::ALL.to_vec(),
            Some(band_type),
            move |value| Message::SetParam(
                eq::params::ParamId::para_type(band).as_index(),
                u8::from(value) as f32,
            ),
        )
        .width(Length::Fixed(100.0)),
        param_knob(state, eq::params::ParamId::para_freq(band).as_index()),
        param_knob(state, eq::params::ParamId::para_gain(band).as_index()),
        param_knob(state, eq::params::ParamId::para_q(band).as_index()),
        bool_toggle(
            state,
            eq::params::ParamId::para_on(band).as_index(),
            "Band",
            ["Off", "On"],
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if state.value(eq::params::ParamId::Channels.as_index()) >= 1.5 {
        band_controls = band_controls.push(
            pick_list(
                eq::gui::Placement::ALL.to_vec(),
                Some(placement),
                move |value| {
                    Message::SetParam(
                        eq::params::ParamId::para_placement(band).as_index(),
                        u8::from(value) as f32,
                    )
                },
            )
            .width(Length::Fixed(85.0)),
        );
    }
    if matches!(
        band_type,
        eq::gui::BandType::LowCut | eq::gui::BandType::HighCut
    ) {
        band_controls = band_controls.push(
            pick_list(
                vec![
                    eq::gui::Slope::Db12,
                    eq::gui::Slope::Db24,
                    eq::gui::Slope::Db48,
                    eq::gui::Slope::Db96,
                    eq::gui::Slope::Brickwall,
                ],
                Some(slope),
                move |value| {
                    Message::SetParam(
                        eq::params::ParamId::para_slope(band).as_index(),
                        u8::from(value) as f32,
                    )
                },
            )
            .width(Length::Fixed(100.0)),
        );
    }
    for index in [
        eq::params::ParamId::para_dyn(band).as_index(),
        eq::params::ParamId::para_dyn_threshold(band).as_index(),
        eq::params::ParamId::para_dyn_ratio(band).as_index(),
        eq::params::ParamId::para_dyn_knee(band).as_index(),
        eq::params::ParamId::para_dyn_range(band).as_index(),
        eq::params::ParamId::para_dyn_attack(band).as_index(),
        eq::params::ParamId::para_dyn_release(band).as_index(),
    ] {
        band_controls = band_controls.push(param_knob(state, index));
    }
    band_controls = band_controls
        .push(
            pick_list(
                vec![eq::gui::DynSource::Internal, eq::gui::DynSource::External],
                Some(source),
                move |value| {
                    Message::SetParam(
                        eq::params::ParamId::para_dyn_source(band).as_index(),
                        if matches!(value, eq::gui::DynSource::External) {
                            1.0
                        } else {
                            0.0
                        },
                    )
                },
            )
            .width(Length::Fixed(95.0)),
        )
        .push(enum_control(
            state,
            eq::params::ParamId::para_dyn_mode(band).as_index(),
            "Dyn Mode",
            &["Band", "Spectral"],
        ))
        .push(
            column![
                text("Listen").size(11),
                horizontal_multi_toggler(
                    ["Off", "On"],
                    usize::from(state.listen_band() == band as u32),
                    move |_| Message::ToggleListen(band),
                )
                .label_position(LabelPosition::Below),
            ]
            .spacing(4)
            .align_x(Alignment::Center),
        )
        .push(
            maolan_baseview::iced::widget::button("Delete").on_press(Message::SetParam(
                eq::params::ParamId::para_on(band).as_index(),
                0.0,
            )),
        );
    column![display_controls, globals, band_controls]
        .spacing(10)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .into()
}

pub fn compressor_controls(state: &InstanceState) -> Element<'static, Message> {
    let band = state
        .band
        .min(state.value(compressor::params::ParamId::BandCount.as_index()) as usize)
        .min(compressor::dsp::MAX_BANDS - 1);
    let mut controls = row![
        param_knob(state, compressor::params::ParamId::Lookahead.as_index()),
        param_knob(state, compressor::params::ParamId::BandCount.as_index()),
        channels_toggle(state, compressor::params::ParamId::Channels.as_index()),
        bool_toggle(
            state,
            compressor::params::ParamId::ExternalSidechain.as_index(),
            "Sidechain",
            ["Internal", "External"],
        ),
        enum_control(
            state,
            compressor::params::ParamId::ScMode.as_index(),
            "Detector",
            &["Peak", "RMS"],
        ),
        bool_toggle(
            state,
            compressor::params::ParamId::Bypass.as_index(),
            "Bypass",
            ["Off", "On"],
        ),
        enum_control(
            state,
            compressor::params::ParamId::Mode.as_index(),
            "Mode",
            &["Compress", "Expand"],
        ),
        enum_control(
            state,
            compressor::params::ParamId::ScBoost.as_index(),
            "SC Boost",
            &["Off", "BT+3", "MT+3", "BT+6", "MT+6"],
        ),
        enum_control(
            state,
            compressor::params::ParamId::Topology.as_index(),
            "Topology",
            &["Classic", "Modern"],
        ),
        display_range_control(state),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if band > 0 {
        controls = controls.push(param_knob(
            state,
            compressor::params::ParamId::split(band - 1).as_index(),
        ));
    }
    for (index, label) in [
        (
            compressor::params::ParamId::band_threshold(band).as_index(),
            "Threshold",
        ),
        (
            compressor::params::ParamId::band_range(band).as_index(),
            "Range",
        ),
        (
            compressor::params::ParamId::band_ratio(band).as_index(),
            "Ratio",
        ),
        (
            compressor::params::ParamId::band_knee(band).as_index(),
            "Knee",
        ),
        (
            compressor::params::ParamId::band_attack(band).as_index(),
            "Attack",
        ),
        (
            compressor::params::ParamId::band_release(band).as_index(),
            "Release",
        ),
        (
            compressor::params::ParamId::band_makeup(band).as_index(),
            "Makeup",
        ),
    ] {
        controls = controls.push(labeled_param_knob(state, index, label));
    }
    column![controls]
        .spacing(0)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .into()
}

pub fn deesser_controls(state: &InstanceState) -> Element<'static, Message> {
    column![
        row![
            param_knob(state, deesser::params::ParamId::Intensity.as_index()),
            param_knob(state, deesser::params::ParamId::Sharpness.as_index()),
            param_knob(state, deesser::params::ParamId::Depth.as_index()),
            param_knob(state, deesser::params::ParamId::Filter.as_index()),
            param_knob(state, deesser::params::ParamId::Monitor.as_index()),
            channels_toggle(state, deesser::params::ParamId::Channels.as_index()),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        history_toggles(state),
    ]
    .spacing(10)
    .width(Length::Fill)
    .align_x(Alignment::Center)
    .into()
}

pub fn gate_controls(state: &InstanceState) -> Element<'static, Message> {
    column![
        row![
            param_knob(state, gate::params::ParamId::Threshold.as_index()),
            param_knob(state, gate::params::ParamId::Ratio.as_index()),
            param_knob(state, gate::params::ParamId::Range.as_index()),
            param_knob(state, gate::params::ParamId::Hysteresis.as_index()),
            param_knob(state, gate::params::ParamId::Attack.as_index()),
            param_knob(state, gate::params::ParamId::Hold.as_index()),
            param_knob(state, gate::params::ParamId::Release.as_index()),
            channels_toggle(state, gate::params::ParamId::Channels.as_index()),
            param_knob(state, gate::params::ParamId::SidechainHpf.as_index()),
            param_knob(state, gate::params::ParamId::SidechainLpf.as_index()),
            bool_toggle(
                state,
                gate::params::ParamId::ExternalSidechain.as_index(),
                "External SC",
                ["Internal", "External"],
            ),
            bool_toggle(
                state,
                gate::params::ParamId::Monitor.as_index(),
                "Monitor",
                ["Off", "On"]
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        gate_meter_controls(state),
    ]
    .spacing(10)
    .width(Length::Fill)
    .align_x(Alignment::Center)
    .into()
}

pub fn limiter_controls(state: &InstanceState) -> Element<'static, Message> {
    column![
        row![
            channels_toggle(state, limiter::params::ParamId::Channels.as_index()),
            param_knob(state, limiter::params::ParamId::Ceiling.as_index()),
            param_knob(state, limiter::params::ParamId::Attack.as_index()),
            param_knob(state, limiter::params::ParamId::Release.as_index()),
            param_knob(state, limiter::params::ParamId::Lookahead.as_index()),
            param_knob(state, limiter::params::ParamId::Window.as_index()),
            labeled_param_knob(
                state,
                limiter::params::ParamId::LinkTransients.as_index(),
                "Link Transients",
            ),
            labeled_param_knob(
                state,
                limiter::params::ParamId::LinkRelease.as_index(),
                "Link Release",
            ),
            limiter_oversampling_control(state),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        history_toggles(state),
    ]
    .spacing(10)
    .width(Length::Fill)
    .align_x(Alignment::Center)
    .into()
}

pub fn controls_view(state: &InstanceState) -> Element<'static, Message> {
    match state.selected_type {
        PluginType::Eq => eq_controls(state),
        PluginType::Compressor => compressor_controls(state),
        PluginType::Deesser => deesser_controls(state),
        PluginType::Gate => gate_controls(state),
        PluginType::Limiter => limiter_controls(state),
        _ => column![text("No controls available for this plug-in")]
            .spacing(0)
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .into(),
    }
}

pub fn view(state: &InstanceState) -> Element<'static, Message> {
    tracks_view(state)
}

pub fn update(state: &mut InstanceState, message: Message) {
    match message {
        Message::SelectInstance(slot) => state.select(slot),
        Message::SelectInstanceBand(slot, band) => {
            state.select(slot);
            state.band = band;
        }
        Message::CreateBand(slot, freq, gain) => state.create_band(slot, freq, gain),
        Message::DeleteBand(slot) => state.delete_compressor_band(slot),
        Message::SetEqBandFreqGain(slot, band, freq, gain) => {
            state.set_eq_band_freq_gain(slot, band, freq, gain);
        }
        Message::SetEqParam(slot, index, value) => {
            state.ensure_selected(slot);
            state.set_value(index, value);
        }
        Message::DragCompressorCurve(slot, band, kind, delta_db) => {
            state.drag_compressor_curve(slot, band, kind, delta_db);
        }
        Message::SetCompressorSplit(slot, split, freq) => {
            state.ensure_selected(slot);
            state.set_value(compressor::params::ParamId::split(split).as_index(), freq);
        }
        Message::ResetCompressorMakeup(slot, band) => {
            state.ensure_selected(slot);
            state.band = band;
            state.set_value(
                compressor::params::ParamId::band_makeup(band).as_index(),
                0.0,
            );
        }
        Message::SetParam(index, value) => state.set_value(index, value),
        Message::ReleaseParam(_) => {}
        Message::SelectBand(band) => state.band = band,
        Message::ToggleListen(band) => state.toggle_listen(band),
        Message::SetDisplayRange(range) => state.display_range_db = range,
        Message::SetShowOriginal(show) => state.show_original_signal = show,
        Message::SetShowProcessed(show) => state.show_processed_signal = show,
        Message::SetShowPreSpectrum(show) => state.show_pre_spectrum = show,
        Message::SetShowPostSpectrum(show) => state.show_post_spectrum = show,
        Message::SetSpectrumFrozen(frozen) => state.spectrum_frozen = frozen,
        Message::SetTilt(tilt) => state.tilt_db_per_oct = tilt,
        Message::SetMatchPeer(slot) => state.match_peer = Some(slot),
        Message::ApplyEqMatch => state.apply_eq_match(),
        Message::NoOp => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_start_with_declared_parameter_defaults() {
        let gate = InstanceState::new(0, PluginType::Gate);
        assert_eq!(
            gate.value(gate::params::ParamId::Threshold.as_index()),
            -50.0
        );
        assert_eq!(gate.value(gate::params::ParamId::Channels.as_index()), 2.0);
        assert_eq!(gate.value(gate::params::ParamId::InputGain.as_index()), 0.0);

        let compressor = InstanceState::new(0, PluginType::Compressor);
        assert_eq!(
            compressor.value(compressor::params::ParamId::BandCount.as_index()),
            1.0
        );

        let limiter = InstanceState::new(0, PluginType::Limiter);
        assert_eq!(
            limiter.value(limiter::params::ParamId::Channels.as_index()),
            2.0
        );
        assert_eq!(
            limiter.value(limiter::params::ParamId::Ceiling.as_index()),
            0.0
        );
        assert_eq!(
            limiter.value(limiter::params::ParamId::Boost.as_index()),
            0.0
        );
    }

    #[test]
    fn display_controls_update_shared_state() {
        let mut state = InstanceState::new(0, PluginType::Compressor);
        assert_eq!(state.display_range_db(), 12.0);
        assert!(state.show_original_signal());
        assert!(!state.show_processed_signal());
        assert!(!state.show_pre_spectrum());
        assert!(state.show_post_spectrum());
        assert!(!state.spectrum_frozen());
        assert_eq!(state.tilt_db_per_oct(), 0.0);

        update(&mut state, Message::SetDisplayRange(30.0));
        update(&mut state, Message::SetShowOriginal(false));
        update(&mut state, Message::SetShowProcessed(true));
        update(&mut state, Message::SetShowPreSpectrum(true));
        update(&mut state, Message::SetShowPostSpectrum(false));
        update(&mut state, Message::SetSpectrumFrozen(true));
        update(&mut state, Message::SetTilt(4.5));
        update(&mut state, Message::SetMatchPeer(7));

        assert_eq!(state.display_range_db(), 30.0);
        assert!(!state.show_original_signal());
        assert!(state.show_processed_signal());
        assert!(state.show_pre_spectrum());
        assert!(!state.show_post_spectrum());
        assert!(state.spectrum_frozen());
        assert_eq!(state.tilt_db_per_oct(), 4.5);
        assert_eq!(state.match_peer(), Some(7));
    }

    #[test]
    fn double_click_creates_an_eq_band_on_the_clicked_instance() {
        let mut state = InstanceState::new(7, PluginType::Eq);
        update(&mut state, Message::CreateBand(7, 1_000.0, 6.0));

        assert_eq!(state.selected_slot(), 7);
        assert_eq!(state.band(), 0);
        assert_eq!(state.value(eq::params::ParamId::para_on(0).as_index()), 1.0);
        assert_eq!(
            state.value(eq::params::ParamId::para_freq(0).as_index()),
            1_000.0
        );
        assert_eq!(
            state.value(eq::params::ParamId::para_gain(0).as_index()),
            6.0
        );
        assert_eq!(state.value(eq::params::ParamId::para_q(0).as_index()), 1.5);
        assert_eq!(
            state.value(eq::params::ParamId::para_type(0).as_index()),
            1.0
        );
        assert_eq!(
            state.value(eq::params::ParamId::para_dyn(0).as_index()),
            0.0
        );
    }

    #[test]
    fn double_click_adds_a_compressor_crossover_and_selects_the_new_band() {
        let mut state = InstanceState::new(9, PluginType::Compressor);
        update(&mut state, Message::CreateBand(9, 1_000.0, 0.0));

        assert_eq!(state.selected_slot(), 9);
        assert_eq!(state.band(), 1);
        assert_eq!(
            state.value(compressor::params::ParamId::BandCount.as_index()),
            2.0
        );
        assert_eq!(
            state.value(compressor::params::ParamId::Split1.as_index()),
            1_000.0
        );
    }

    #[test]
    fn dragging_an_eq_node_updates_the_clicked_band() {
        let mut state = InstanceState::new(u32::MAX, PluginType::Eq);
        update(&mut state, Message::SelectInstanceBand(u32::MAX, 2));
        update(
            &mut state,
            Message::SetEqBandFreqGain(u32::MAX, 2, 2_000.0, 7.0),
        );

        assert_eq!(state.band(), 2);
        assert_eq!(
            state.value(eq::params::ParamId::para_freq(2).as_index()),
            2_000.0
        );
        assert_eq!(
            state.value(eq::params::ParamId::para_gain(2).as_index()),
            7.0
        );
    }

    #[test]
    fn dragging_compressor_curves_and_splits_updates_the_clicked_instance() {
        let mut state = InstanceState::new(u32::MAX, PluginType::Compressor);
        update(
            &mut state,
            Message::SetParam(compressor::params::ParamId::BandCount.as_index(), 2.0),
        );
        update(&mut state, Message::SelectInstanceBand(u32::MAX, 1));
        update(
            &mut state,
            Message::DragCompressorCurve(u32::MAX, 1, CompressorCurveKind::Threshold, -6.0),
        );
        update(&mut state, Message::SetCompressorSplit(u32::MAX, 0, 400.0));

        assert_eq!(state.band(), 1);
        assert_eq!(
            state.value(compressor::params::ParamId::B2Threshold.as_index()),
            -9.0
        );
        assert_eq!(
            state.value(compressor::params::ParamId::Split1.as_index()),
            400.0
        );

        update(
            &mut state,
            Message::SetParam(compressor::params::ParamId::B2Makeup.as_index(), 5.0),
        );
        update(&mut state, Message::ResetCompressorMakeup(u32::MAX, 1));
        assert_eq!(
            state.value(compressor::params::ParamId::B2Makeup.as_index()),
            0.0
        );
    }

    #[test]
    fn deleting_a_compressor_instance_band_updates_crossovers_and_settings() {
        let mut state = InstanceState::new(u32::MAX, PluginType::Compressor);
        for (id, value) in [
            (compressor::params::ParamId::BandCount, 3.0),
            (compressor::params::ParamId::Split1, 200.0),
            (compressor::params::ParamId::Split2, 500.0),
            (compressor::params::ParamId::B1Threshold, -10.0),
            (compressor::params::ParamId::B2Threshold, -20.0),
            (compressor::params::ParamId::B3Threshold, -30.0),
        ] {
            update(&mut state, Message::SetParam(id.as_index(), value));
        }
        update(&mut state, Message::SelectBand(0));

        update(&mut state, Message::DeleteBand(u32::MAX));

        assert_eq!(
            state.value(compressor::params::ParamId::BandCount.as_index()),
            2.0
        );
        assert_eq!(
            state.value(compressor::params::ParamId::Split1.as_index()),
            500.0
        );
        assert_eq!(
            state.value(compressor::params::ParamId::B1Threshold.as_index()),
            -20.0
        );
        assert_eq!(
            state.value(compressor::params::ParamId::B2Threshold.as_index()),
            -30.0
        );
        assert_eq!(state.band(), 0);
    }

    #[test]
    fn compressor_curve_callbacks_select_the_band_under_the_cursor() {
        let curve = compressor_curve(
            9,
            CompressorCurveKind::Threshold,
            Vec::new(),
            CompressorCurveStyle {
                color: Color::WHITE,
                selected_color: Color::WHITE,
                selected: false,
                selected_band: None,
            },
            vec![200.0, 2_000.0],
        );
        let selected = curve.on_select_at.as_ref().unwrap()(500.0);
        assert!(matches!(selected, Message::SelectInstanceBand(9, 1)));
        let dragged = curve.on_drag_db_at.as_ref().unwrap()(500.0, -3.0);
        assert!(matches!(
            dragged,
            Message::DragCompressorCurve(9, 1, CompressorCurveKind::Threshold, delta)
                if (delta + 3.0).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn compressor_cards_include_crossovers_and_band_contours() {
        let ActiveParameters::Plugin(parameters) = parameters_for_type(PluginType::Compressor)
        else {
            unreachable!();
        };
        let mut parameters = *parameters;
        parameters.values[compressor::params::ParamId::BandCount.as_index()] = 2.0;
        parameters.values[compressor::params::ParamId::Split1.as_index()] = 400.0;
        parameters.values[compressor::params::ParamId::B1Threshold.as_index()] = -12.0;
        parameters.values[compressor::params::ParamId::B2Threshold.as_index()] = -20.0;

        let points =
            compressor_curve_points(&parameters, bus::CompressorGrData::default(), 48_000.0);

        assert_eq!(points.splits, vec![400.0]);
        assert_eq!(points.gain.len(), 192);
        assert_eq!(points.range.len(), 192);
        assert_eq!(points.threshold.len(), 192);
        assert!((points.threshold[0].1 + 12.0).abs() < 0.01);
        assert!((points.threshold[191].1 + 20.0).abs() < 0.01);
    }

    #[test]
    fn collisions_use_visible_zero_and_brighten_with_level() {
        let zero = crate::common::spectrum::spectrum_zero_db(12.0, CARD_SPECTRUM_RANGE);
        assert!((zero + 22.36).abs() < 0.01);
        assert_eq!(magnitude(-90.0, zero), 0.0);
        assert_eq!(collision_alpha(magnitude(zero, zero), 1.0), 0.0);
        assert_eq!(collision_alpha(1.2, 0.0), 0.0);
        let peak = magnitude(-15.0, zero);
        assert!(collision_alpha(peak, peak) > 0.0);
        let a = magnitude(zero - 5.0, zero);
        assert_eq!(collision_alpha(a + a, a), 0.0);
        assert_eq!(collision_alpha(10.0, 1.0), 0.0);
        assert!(collision_alpha(4.0, 2.0) > collision_alpha(4.0, 1.1));
        assert!(collision_alpha(5.0, 2.0) > collision_alpha(4.0, 2.0));
    }

    #[test]
    fn only_cards_above_their_own_zero_line_turn_red() {
        let mut cards = Vec::new();
        for kind in [PluginType::Eq, PluginType::Compressor] {
            let data = PluginSharedData::new(kind);
            let mut state = InstanceState::new(data.slot_index(), kind);
            state.own_eq_levels.post_spectrum[0][41..44].copy_from_slice(&[-26.0, -15.0, -26.0]);
            let mut card = instance_card(&state, &data);
            card.spectrum[0][41..44].copy_from_slice(&[-26.0, -26.0, -15.0]);
            cards.push(card);
        }
        let mut tracks = [TrackCards {
            name: String::new(),
            cards,
            selected: false,
        }];
        mark_collisions(&mut tracks, 12.0);
        let cards = &tracks[0].cards;
        let eq = &cards[0].eq_canvas.as_ref().unwrap().collisions;
        let compressor = &cards[1].collisions;
        assert_eq!(eq.intensity(41), 0.0);
        assert_eq!(compressor.intensity(41), 0.0);
        assert!(eq.intensity(42) > 0.0);
        assert_eq!(compressor.intensity(42), 0.0);
        assert_eq!(eq.intensity(43), 0.0);
        assert!(compressor.intensity(43) > 0.0);
    }

    #[test]
    fn instance_spectrum_resampling_interpolates_between_fft_bins() {
        let mut output = [0.0; 5];
        resample_spectrum(&[-60.0, -30.0, 0.0], &mut output);
        assert_eq!(output, [-60.0, -45.0, -30.0, -15.0, 0.0]);
    }

    #[test]
    fn own_compressor_card_uses_live_gui_parameters_without_bus_reads() {
        let data = PluginSharedData::new(PluginType::Compressor);
        let mut state = InstanceState::new(data.slot_index(), PluginType::Compressor);
        let ActiveParameters::Plugin(parameters) = parameters_for_type(PluginType::Compressor)
        else {
            unreachable!();
        };
        let mut parameters = *parameters;
        parameters.values[compressor::params::ParamId::BandCount.as_index()] = 2.0;
        parameters.values[compressor::params::ParamId::Split1.as_index()] = 400.0;
        parameters.values[compressor::params::ParamId::B1Threshold.as_index()] = -12.0;
        state.own_parameters = parameters;

        let card = instance_card(&state, &data);
        let curves = card.compressor_curves.expect("Compressor curves");
        assert_eq!(curves.splits, vec![400.0]);
        assert!((curves.threshold[0].1 + 12.0).abs() < 0.01);
    }

    #[test]
    fn own_eq_card_uses_live_gui_parameters_without_bus_reads() {
        let data = PluginSharedData::new(PluginType::Eq);
        let mut state = InstanceState::new(data.slot_index(), PluginType::Eq);
        let ActiveParameters::Eq(parameters) = parameters_for_type(PluginType::Eq) else {
            unreachable!();
        };
        let mut parameters = *parameters;
        parameters.values[eq::params::ParamId::para_on(0).as_index()] = 1.0;
        parameters.values[eq::params::ParamId::para_gain(0).as_index()] = 6.0;
        state.own_eq_parameters = parameters;

        let card = instance_card(&state, &data);
        assert!(card.eq_canvas.is_some());
    }

    #[test]
    fn remote_compressor_card_reads_published_band_parameters() {
        let _guard = bus::tests::setup();
        bus::tests::reset_billboard();
        let id = bus::next_instance_id();
        let data = bus::register(id, PluginSharedData::new(PluginType::Compressor));
        let ActiveParameters::Plugin(parameters) = parameters_for_type(PluginType::Compressor)
        else {
            unreachable!();
        };
        let mut parameters = *parameters;
        parameters.revision = 1;
        parameters.values[compressor::params::ParamId::BandCount.as_index()] = 2.0;
        parameters.values[compressor::params::ParamId::Split1.as_index()] = 400.0;
        parameters.values[compressor::params::ParamId::B1Threshold.as_index()] = -12.0;
        bus::write_plugin_parameters(data.slot_index(), &parameters);
        let state = InstanceState::new(u32::MAX, PluginType::Eq);

        let card = instance_card(&state, &data);
        let curves = card.compressor_curves.expect("remote Compressor curves");
        assert_eq!(curves.splits, vec![400.0]);
        assert!((curves.threshold[0].1 + 12.0).abs() < 0.01);

        bus::unregister(id);
    }

    #[test]
    fn remote_history_card_reads_published_peak_data() {
        let _guard = bus::tests::setup();
        bus::tests::reset_billboard();
        let id = bus::next_instance_id();
        let data = bus::register(
            id,
            PluginSharedData::new(PluginType::Limiter).with_history(),
        );
        data.history_slot().expect("history slot").write(|history| {
            history.write_index = 1;
            history.write_position = 0.5;
            history.input_peaks[0][0] = 0.75;
            history.output_peaks[0][0] = 0.5;
            history.reduction[0][0] = 4.0;
        });
        let state = InstanceState::new(u32::MAX, PluginType::Eq);

        let card = instance_card(&state, &data);
        let (history, _) = card.history.expect("remote history");
        assert_eq!(history.write_index, 1);
        assert_eq!(history.input_peaks[0][0], 0.75);
        assert_eq!(history.output_peaks[0][0], 0.5);
        assert_eq!(history.reduction[0][0], 4.0);

        bus::unregister(id);
    }

    #[test]
    fn definitions_cover_every_remote_parameter() {
        for (plugin_type, count) in [
            (PluginType::Eq, eq::params::PARAMS.len()),
            (PluginType::Compressor, compressor::params::PARAMS.len()),
            (PluginType::Deesser, deesser::params::PARAMS.len()),
            (PluginType::Gate, gate::params::PARAMS.len()),
            (PluginType::Limiter, limiter::params::PARAMS.len()),
        ] {
            for index in 0..count {
                let definition = definition(plugin_type, index);
                assert!(!definition.name.is_empty());
                assert!(definition.min <= definition.max);
                assert!(definition.step > 0.0);
            }
        }
    }
}
