use std::{collections::BTreeMap, fmt};

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::common::param_store::ParamStore;
use crate::reverb::params::{PARAMS, ParamId, sanitize_param_value};

pub const STATE_HEADER_PREFIX: &str = "maolan-reverb-state-v";
const CURRENT_STATE_VERSION: &str = "0.2.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginState {
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default, deserialize_with = "deserialize_params")]
    pub params: BTreeMap<String, f64>,
    #[serde(default, rename = "IRPath")]
    pub ir_path: String,
}

fn default_version() -> String {
    CURRENT_STATE_VERSION.to_string()
}

impl Default for PluginState {
    fn default() -> Self {
        Self {
            version: CURRENT_STATE_VERSION.to_string(),
            params: BTreeMap::new(),
            ir_path: String::new(),
        }
    }
}

impl PluginState {
    pub fn from_runtime(params: &ParamStore<ParamId>, ir_path: String) -> Self {
        let params = PARAMS
            .iter()
            .map(|def| (def.name.to_string(), params.get(def.id)))
            .collect();
        Self {
            version: CURRENT_STATE_VERSION.to_string(),
            params,
            ir_path,
        }
    }

    pub fn apply(self, params: &ParamStore<ParamId>) -> String {
        for def in PARAMS {
            let value = self.params.get(def.name).copied().unwrap_or(def.default);
            params.set(def.id, sanitize_param_value(def.id, value));
        }
        self.ir_path
    }

    pub fn to_bytes(&self, header_prefix: &str) -> Result<Vec<u8>, serde_json::Error> {
        let mut text = format!("{header_prefix}{}\n", self.version);
        text.push_str(&serde_json::to_string(self)?);
        Ok(text.into_bytes())
    }

    pub fn from_bytes(bytes: &[u8], header_prefix: &str) -> Result<Self, String> {
        let text =
            std::str::from_utf8(bytes).map_err(|e| format!("state is not valid UTF-8: {e}"))?;
        let json_text = if let Some(line_end) = text.find('\n') {
            let header = &text[..line_end];
            if header.starts_with(header_prefix) {
                &text[line_end + 1..]
            } else {
                text
            }
        } else {
            text
        };
        serde_json::from_str(json_text).map_err(|e| format!("failed to parse plugin state: {e}"))
    }
}

fn deserialize_params<'de, D>(deserializer: D) -> Result<BTreeMap<String, f64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct ParamsVisitor;

    impl<'de> Visitor<'de> for ParamsVisitor {
        type Value = BTreeMap<String, f64>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("an array or map of reverb parameter values")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut map = BTreeMap::new();
            let mut index = 0usize;
            while let Some(value) = seq.next_element::<f64>()? {
                if let Some(def) = PARAMS.get(index) {
                    map.insert(def.name.to_string(), value);
                }
                index += 1;
            }
            Ok(map)
        }

        fn visit_map<A>(self, mut map_access: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = map_access.next_entry::<String, f64>()? {
                map.insert(key, value);
            }
            Ok(map)
        }
    }

    deserializer.deserialize_any(ParamsVisitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrips_ir_path_and_engine() {
        let params = ParamStore::new();
        params.set(ParamId::Engine, 1.0);
        let state = PluginState::from_runtime(&params, "/tmp/hall.wav".to_string());
        let bytes = state.to_bytes(STATE_HEADER_PREFIX).unwrap();

        let restored = PluginState::from_bytes(&bytes, STATE_HEADER_PREFIX).unwrap();
        let loaded = ParamStore::new();
        let ir_path = restored.apply(&loaded);

        assert_eq!(ir_path, "/tmp/hall.wav");
        assert_eq!(loaded.get(ParamId::Engine), 1.0);
    }
}
