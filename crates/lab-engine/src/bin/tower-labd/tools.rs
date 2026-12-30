//! The tool registry: every tool a run can name. Stable ids (stored in history), an i18n label key (the frontends
//! render it), the English title of machine-facing texts (the queue row), the input kind and the user params it
//! reads. Which engine runs a tool is `engines.toml` data; the three legacy mode names stay accepted on input.

use lab_engine::wire::InputKind;

pub struct Tool {
    pub id: &'static str,
    pub label_key: &'static str,
    pub title: &'static str,
    pub input: InputKind,
    pub params: &'static [&'static str],
}

pub const TOOLS: &[Tool] = &[
    Tool { id: "freisteller", label_key: "lab.tool.freisteller", title: "Cutout", input: InputKind::Image, params: &["no_wheels", "mirror_clean", "prompt"] },
    Tool { id: "bearbeiten", label_key: "lab.tool.bearbeiten", title: "Edit", input: InputKind::Image, params: &["prompt"] },
    Tool { id: "umfaerben", label_key: "lab.tool.umfaerben", title: "Recolor", input: InputKind::Image, params: &["target", "value", "hex", "extra"] },
    Tool { id: "factorize", label_key: "lab.tool.factorize", title: "Factorize", input: InputKind::Model3d, params: &["directions", "seed", "target_px", "post"] },
];

/// Legacy mode string → tool id. Accepted on input, never emitted.
const LEGACY: &[(&str, &str)] = &[("nobg", "freisteller"), ("edit", "bearbeiten"), ("color", "umfaerben")];

pub fn get(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.id == id)
}

/// A request's tool string, legacy aliases included.
pub fn resolve(id: &str) -> Option<&'static Tool> {
    get(LEGACY.iter().find(|(old, _)| *old == id).map_or(id, |(_, new)| new))
}

pub fn ids() -> Vec<&'static str> {
    TOOLS.iter().map(|t| t.id).collect()
}

/// The model formats the factorize rig imports.
pub const MODEL_EXTS: &[&str] = &["glb", "gltf", "obj", "stl", "fbx"];
/// The picture formats the image tools accept.
pub const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

pub fn accepts(input: InputKind, ext: &str) -> bool {
    let ext = ext.to_ascii_lowercase();
    match input {
        InputKind::Image => IMAGE_EXTS.contains(&ext.as_str()),
        InputKind::Model3d => MODEL_EXTS.contains(&ext.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_resolves_ids_and_legacy_aliases() {
        for t in TOOLS {
            assert_eq!(resolve(t.id).map(|x| x.id), Some(t.id));
            assert!(t.label_key.starts_with("lab.tool."));
        }
        for (legacy, id) in LEGACY {
            assert_eq!(resolve(legacy).map(|t| t.id), Some(*id));
            assert!(get(legacy).is_none(), "get() is exact-id only");
        }
        assert!(resolve("flip").is_none(), "flip is a local transform, not a tool");
        assert!(accepts(InputKind::Model3d, "GLB") && !accepts(InputKind::Image, "glb") && accepts(InputKind::Image, "jpg"));
    }
}
