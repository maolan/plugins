use maolan_clap::ffi::{
    CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_STEPPED,
    CLAP_PARAM_REQUIRES_PROCESS,
};

use crate::lag::dsp::MAX_DELAY_SAMPLES;

crate::define_params! {
    pub enum ParamId {
        Left = 0,
        Right = 1,
        Link = 2,
        Channels = 3,
    }
    pub const PARAMS: [ParamDef] = [
        {
            id: ParamId::Left,
            name: "Left Lag",
            module: "Latency",
            min: 0.0,
            max: MAX_DELAY_SAMPLES as f64,
            default: 0.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Right,
            name: "Right Lag",
            module: "Latency",
            min: 0.0,
            max: MAX_DELAY_SAMPLES as f64,
            default: 0.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Link,
            name: "Link Channels",
            module: "Latency",
            min: 0.0,
            max: 1.0,
            default: 0.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Channels,
            name: "Channels",
            module: "Configuration",
            min: 1.0,
            max: 2.0,
            default: 2.0,
            step: 1.0,
            flags: ENUM_FLAGS,
        }
    ];
}

const AUTOMATABLE: u32 = CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_REQUIRES_PROCESS;
const STEPPED: u32 = AUTOMATABLE | CLAP_PARAM_IS_STEPPED;
const ENUM_FLAGS: u32 = STEPPED | CLAP_PARAM_IS_ENUM;
