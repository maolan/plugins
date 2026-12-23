use maolan_clap::ffi::{
    CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_STEPPED,
    CLAP_PARAM_REQUIRES_PROCESS,
};
use maolan_widgets::app::options::{PIANO_SCALE_ROOT_ALL, PianoScale, PianoScaleRoot};

pub const DEFAULT_SCALE_INDEX: usize = 13;

crate::define_params! {
    pub enum ParamId {
        Scale = 0,
        Root = 1,
        Strength = 2,
        Response = 3,
        FormantCorrection = 4,
        ReferenceHz = 5,
        ClarityThreshold = 6,
    }
    pub const PARAMS: [ParamDef] = [
        {
            id: ParamId::Scale,
            name: "Scale",
            module: "Correction",
            min: 0.0,
            max: 46.0,
            default: 13.0,
            step: 1.0,
            flags: STEPPED | CLAP_PARAM_IS_ENUM,
        }
        {
            id: ParamId::Root,
            name: "Root",
            module: "Correction",
            min: 0.0,
            max: 11.0,
            default: 0.0,
            step: 1.0,
            flags: STEPPED | CLAP_PARAM_IS_ENUM,
        }
        {
            id: ParamId::Strength,
            name: "Strength",
            module: "Correction",
            min: 0.0,
            max: 100.0,
            default: 100.0,
            step: 1.0,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::Response,
            name: "Response",
            module: "Correction",
            min: 1.0,
            max: 500.0,
            default: 50.0,
            step: 1.0,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::FormantCorrection,
            name: "Formant Correction",
            module: "Correction",
            min: 0.0,
            max: 1.0,
            default: 1.0,
            step: 1.0,
            flags: STEPPED,
        }
        {
            id: ParamId::ReferenceHz,
            name: "Reference Hz",
            module: "Detection",
            min: 420.0,
            max: 460.0,
            default: 440.0,
            step: 1.0,
            flags: AUTOMATABLE,
        }
        {
            id: ParamId::ClarityThreshold,
            name: "Clarity Threshold",
            module: "Detection",
            min: 0.0,
            max: 1.0,
            default: 0.7,
            step: 0.01,
            flags: AUTOMATABLE,
        }
    ];
}

const AUTOMATABLE: u32 = CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_REQUIRES_PROCESS;
const STEPPED: u32 = AUTOMATABLE | CLAP_PARAM_IS_STEPPED;

pub fn scale(value: f64) -> PianoScale {
    PianoScale::ALL[(value.round() as usize).min(PianoScale::ALL.len() - 1)]
}

pub fn root(value: f64) -> PianoScaleRoot {
    PIANO_SCALE_ROOT_ALL[(value.round() as usize).min(PIANO_SCALE_ROOT_ALL.len() - 1)]
}

pub fn value_text(id: ParamId, value: f64) -> String {
    match id {
        ParamId::Scale => scale(value).label().to_string(),
        ParamId::Root => root(value).to_string(),
        ParamId::Strength => format!("{value:.0} %"),
        ParamId::Response => format!("{value:.0} ms"),
        ParamId::FormantCorrection => if value >= 0.5 { "On" } else { "Off" }.to_string(),
        ParamId::ReferenceHz => format!("{value:.0} Hz"),
        ParamId::ClarityThreshold => format!("{value:.2}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromatic_is_the_default_scale() {
        let default = PARAMS[ParamId::Scale.as_index()].default;
        assert_eq!(default as usize, DEFAULT_SCALE_INDEX);
        assert_eq!(scale(default), PianoScale::Chromatic);
        assert_eq!(scale(default).intervals().len(), 12);
    }

    #[test]
    fn every_piano_roll_scale_is_available() {
        assert_eq!(
            PARAMS[ParamId::Scale.as_index()].max as usize + 1,
            PianoScale::ALL.len()
        );
    }
}
