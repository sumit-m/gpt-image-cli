//! `presets.ini`: ready-made settings applied with `--preset <name>`.
//! Precedence: flag ▸ preset ▸ default. The preset's prompt is appended to
//! the command's with ", ", or used alone when the command gives none.

use crate::ini;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Preset {
    pub model_id: Option<String>,
    pub aspect_ratio: Option<String>,
    pub background: Option<String>,
    pub prompt: Option<String>,
}

pub fn find(text: &str, name: &str) -> Option<Preset> {
    let sections = ini::parse(text);
    let fields = ini::section(&sections, name)?;
    let get = |key: &str| ini::get(fields, key).map(str::to_string);
    Some(Preset {
        model_id: get("model_id"),
        aspect_ratio: get("aspect_ratio"),
        background: get("background"),
        prompt: get("prompt"),
    })
}

pub fn join_prompt(command: Option<&str>, preset: Option<&str>) -> Option<String> {
    let command = command.map(str::trim).filter(|p| !p.is_empty());
    let preset = preset.map(str::trim).filter(|p| !p.is_empty());
    match (command, preset) {
        (Some(c), Some(p)) => Some(format!("{c}, {p}")),
        (Some(one), None) | (None, Some(one)) => Some(one.to_string()),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_by_name_and_prompt_joining() {
        let preset = find(
            "[Sticker]\naspect_ratio=1:1\nbackground=transparent\nprompt=flat\n",
            "sticker",
        )
        .unwrap();
        assert_eq!(preset.background.as_deref(), Some("transparent"));
        assert_eq!(preset.model_id, None);
        assert!(find("[a]\n", "b").is_none());
        assert_eq!(
            join_prompt(Some("a fox"), Some("flat")).unwrap(),
            "a fox, flat"
        );
        assert_eq!(join_prompt(Some(" "), Some("flat")).unwrap(), "flat");
        assert_eq!(join_prompt(None, None), None);
    }
}
