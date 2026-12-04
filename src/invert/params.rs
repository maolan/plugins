use maolan_clap::ffi::{
    CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_STEPPED,
    CLAP_PARAM_REQUIRES_PROCESS,
};

crate::define_params! {
    pub enum ParamId {
        Left = 0,
        Right = 1,
        Channels = 2,
    }
    pub const PARAMS: [ParamDef] = [
        {
            id: ParamId::Left,
            name: "Invert Left",
            module: "Polarity",
            min: 0.0,
            max: 1.0,
            default: 0.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::Right,
            name: "Invert Right",
            module: "Polarity",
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
