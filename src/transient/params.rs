use maolan_clap::ffi::{
    CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_STEPPED, CLAP_PARAM_REQUIRES_PROCESS,
};

crate::define_params! {
    pub enum ParamId {
        BandCount = 0,
        Split1 = 1,
        Split2 = 2,
        Split3 = 3,
        MasterRange = 4,
        MasterSensitivity = 5,
        Duration = 6,
        Release = 7,
        OutputGain = 8,
        Band1On = 9,
        Band1Range = 10,
        Band1Sensitivity = 11,
        Band2On = 12,
        Band2Range = 13,
        Band2Sensitivity = 14,
        Band3On = 15,
        Band3Range = 16,
        Band3Sensitivity = 17,
        Band4On = 18,
        Band4Range = 19,
        Band4Sensitivity = 20,
    }
    pub const PARAMS: [ParamDef] = [
        {
            id: ParamId::BandCount,
            name: "Band Count",
            module: "Configuration",
            min: 1.0,
            max: 4.0,
            default: 1.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Split1,
            name: "Crossover 1",
            module: "Configuration",
            min: 20.0,
            max: 20000.0,
            default: 120.0,
            step: 1.0,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Split2,
            name: "Crossover 2",
            module: "Configuration",
            min: 20.0,
            max: 20000.0,
            default: 1000.0,
            step: 1.0,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Split3,
            name: "Crossover 3",
            module: "Configuration",
            min: 20.0,
            max: 20000.0,
            default: 6000.0,
            step: 1.0,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::MasterRange,
            name: "Master Range",
            module: "Master",
            min: -90.0,
            max: 20.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::MasterSensitivity,
            name: "Master Sensitivity",
            module: "Master",
            min: -90.0,
            max: 20.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Duration,
            name: "Duration",
            module: "Master",
            min: 0.01,
            max: 500.0,
            default: 5.0,
            step: 0.01,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Release,
            name: "Release",
            module: "Master",
            min: 0.5,
            max: 500.0,
            default: 20.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::OutputGain,
            name: "Output Gain",
            module: "Master",
            min: -18.0,
            max: 18.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band1On,
            name: "Band 1 On",
            module: "Band 1",
            min: 0.0,
            max: 1.0,
            default: 1.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Band1Range,
            name: "Band 1 Range",
            module: "Band 1",
            min: -90.0,
            max: 20.0,
            default: -6.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band1Sensitivity,
            name: "Band 1 Sensitivity",
            module: "Band 1",
            min: -90.0,
            max: 20.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band2On,
            name: "Band 2 On",
            module: "Band 2",
            min: 0.0,
            max: 1.0,
            default: 1.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Band2Range,
            name: "Band 2 Range",
            module: "Band 2",
            min: -90.0,
            max: 20.0,
            default: -6.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band2Sensitivity,
            name: "Band 2 Sensitivity",
            module: "Band 2",
            min: -90.0,
            max: 20.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band3On,
            name: "Band 3 On",
            module: "Band 3",
            min: 0.0,
            max: 1.0,
            default: 1.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Band3Range,
            name: "Band 3 Range",
            module: "Band 3",
            min: -90.0,
            max: 20.0,
            default: -6.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band3Sensitivity,
            name: "Band 3 Sensitivity",
            module: "Band 3",
            min: -90.0,
            max: 20.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band4On,
            name: "Band 4 On",
            module: "Band 4",
            min: 0.0,
            max: 1.0,
            default: 1.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Band4Range,
            name: "Band 4 Range",
            module: "Band 4",
            min: -90.0,
            max: 20.0,
            default: -6.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Band4Sensitivity,
            name: "Band 4 Sensitivity",
            module: "Band 4",
            min: -90.0,
            max: 20.0,
            default: 0.0,
            step: 0.1,
            flags: AUTOMATABLE,
        }
    ];
}

impl ParamId {
    pub fn band_on(band: usize) -> Self {
        Self::from_raw(9 + band as u32 * 3).unwrap()
    }

    pub fn band_range(band: usize) -> Self {
        Self::from_raw(10 + band as u32 * 3).unwrap()
    }

    pub fn band_sensitivity(band: usize) -> Self {
        Self::from_raw(11 + band as u32 * 3).unwrap()
    }

    pub fn split(index: usize) -> Self {
        Self::from_raw(1 + index as u32).unwrap()
    }
}

const AUTOMATABLE: u32 = CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_REQUIRES_PROCESS;
const STEPPED: u32 = AUTOMATABLE | CLAP_PARAM_IS_STEPPED;
