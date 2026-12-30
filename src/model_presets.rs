//! Curated model presets offered by the management API and clients.
//!
//! The list is deliberately embedded in the binary: adding a model never
//! depends on a network request or on a mutable remote catalog.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPreset {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: String,
}

/// Initial curated selection. Draft/DFlash repositories are intentionally not
/// standalone presets; Splash resolves them as part of the target assembly.
pub fn curated_models() -> Vec<ModelPreset> {
    vec![
        ModelPreset {
            id: "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL".into(),
            name: "Qwen4 35B A3B · UD Q4_K_XL".into(),
            aliases: vec!["qwen4-35b".into(), "qwen4-q4-xl".into()],
            description: "Großes Qwen4-Modell mit UD-Q4_K_XL-Quantisierung".into(),
        },
        ModelPreset {
            id: "unsloth/Qwen3.8-27B-GGUF:UD-Q4_K_M".into(),
            name: "Qwen3.8 27B · UD Q4_K_M".into(),
            aliases: vec!["qwen3.8-27b".into(), "qwen3.8-q4".into()],
            description: "Qwen3.8-Modell mit UD-Q4_K_M-Quantisierung".into(),
        },
    ]
}

pub fn preset_by_id(id: &str) -> Option<ModelPreset> {
    curated_models().into_iter().find(|preset| preset.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_unique_ids_and_aliases() {
        let presets = curated_models();
        assert!(presets.len() >= 2);
        let mut ids = std::collections::HashSet::new();
        let mut aliases = std::collections::HashSet::new();
        for preset in presets {
            assert!(ids.insert(preset.id.clone()));
            for alias in preset.aliases {
                assert!(aliases.insert(alias));
            }
        }
    }
}
