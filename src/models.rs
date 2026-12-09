//! The `models.ini` catalog: each model's aspects with their pixel sizes
//! (mage's `aspect_size_<res>` key), backgrounds and reference limit. Edit
//! the file to add a model or change a size; no rebuild.

use serde_json::{json, Map, Value};

use crate::ini;

/// One request makes one image (the backend ignores `n`); `--count` loops.
pub const IMAGE_COUNT_MAX: u32 = 10;

/// Pixel sizes by aspect at one resolution.
pub type SizeTable = Vec<(String, (u32, u32))>;

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub id: String,
    pub architecture: String,
    pub display: String,
    pub media: String,
    pub aspects: Vec<String>,
    pub aspect_default: Option<String>,
    pub resolutions: Vec<String>,
    pub res_default: Option<String>,
    /// `(resolution, [(aspect, (w, h))])`, from `aspect_size_<res>`.
    pub sizes: Vec<(String, SizeTable)>,
    pub backgrounds: Vec<String>,
    pub background_default: Option<String>,
    pub speed: Option<String>,
    pub max_refs: Option<u32>,
}

fn size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

pub fn parse(text: &str) -> Vec<Model> {
    ini::parse(text)
        .into_iter()
        .map(|(id, fields)| {
            let get = |key: &str| ini::get(&fields, key).map(str::to_string);
            let listed = |key: &str| get(key).map(|v| ini::list(&v)).unwrap_or_default();
            let aspects = listed("aspects");
            let resolutions = listed("resolutions");
            let backgrounds = listed("backgrounds");
            let sizes = resolutions
                .iter()
                .map(|res| {
                    let pairs = listed(&format!("aspect_size_{res}"))
                        .iter()
                        .zip(&aspects)
                        .filter_map(|(s, a)| Some((a.clone(), size(s)?)))
                        .collect();
                    (res.clone(), pairs)
                })
                .collect();
            Model {
                architecture: get("architecture").unwrap_or_else(|| "openai".into()),
                display: get("display").unwrap_or_else(|| id.clone()),
                media: get("media").unwrap_or_else(|| "image".into()),
                aspect_default: get("aspect_default").or_else(|| aspects.first().cloned()),
                res_default: get("res_default").or_else(|| resolutions.first().cloned()),
                background_default: get("background_default")
                    .or_else(|| backgrounds.first().cloned()),
                speed: get("speed"),
                max_refs: get("max_refs")
                    .and_then(|n| n.trim().parse().ok())
                    .filter(|n| *n > 0),
                id,
                aspects,
                resolutions,
                sizes,
                backgrounds,
            }
        })
        .collect()
}

/// A model by id or display name, ignoring case.
pub fn find<'a>(models: &'a [Model], wanted: &str) -> Option<&'a Model> {
    models
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            models
                .iter()
                .find(|m| m.display.eq_ignore_ascii_case(wanted))
        })
}

fn ratio(aspect: &str) -> Option<f64> {
    let (w, h) = aspect.split_once(':')?;
    Some(w.parse::<f64>().ok()? / h.parse::<f64>().ok()?)
}

impl Model {
    pub fn aspect(&self, wanted: &str) -> Option<&str> {
        self.aspects
            .iter()
            .find(|a| a.eq_ignore_ascii_case(wanted.trim()))
            .map(String::as_str)
    }

    pub fn background(&self, wanted: &str) -> Option<&str> {
        self.backgrounds
            .iter()
            .find(|b| b.eq_ignore_ascii_case(wanted.trim()))
            .map(String::as_str)
    }

    /// The pixel size listed for `aspect` at `resolution`; None for `auto`.
    pub fn size_of(&self, resolution: &str, aspect: &str) -> Option<(u32, u32)> {
        self.sizes
            .iter()
            .find(|(res, _)| res == resolution)?
            .1
            .iter()
            .find(|(a, _)| a == aspect)
            .map(|(_, s)| *s)
    }

    /// The listed ratio closest to a `width`x`height` image (never `auto`).
    pub fn nearest_aspect(&self, width: usize, height: usize) -> Option<&str> {
        let actual = width as f64 / height.max(1) as f64;
        self.aspects
            .iter()
            .filter_map(|a| Some((a.as_str(), (ratio(a)? / actual).ln().abs())))
            .min_by(|x, y| x.1.total_cmp(&y.1))
            .map(|(a, _)| a)
    }

    /// `gpt-image models`: `arch  model_id  display  [resolutions]  speed`.
    pub fn line(&self) -> String {
        format!(
            "{}  {}  {}  [{}]  {}",
            self.architecture,
            self.id,
            self.display,
            self.resolutions.join(","),
            self.speed.as_deref().unwrap_or("")
        )
        .trim_end()
        .to_string()
    }

    /// `gpt-image models --json`: imagine's keys plus `sizes` and `backgrounds`.
    pub fn to_json(&self) -> Value {
        let sizes: Map<String, Value> = self
            .sizes
            .iter()
            .map(|(res, pairs)| {
                let by_aspect: Map<String, Value> = pairs
                    .iter()
                    .map(|(a, (w, h))| (a.clone(), json!(format!("{w}x{h}"))))
                    .collect();
                (res.clone(), Value::Object(by_aspect))
            })
            .collect();
        json!({
            "model_id": self.id,
            "architecture": self.architecture,
            "display": self.display,
            "media": self.media,
            "aspects": self.aspects,
            "aspect_default": self.aspect_default,
            "resolutions": self.resolutions,
            "res_default": self.res_default,
            "sizes": sizes,
            "backgrounds": self.backgrounds,
            "background_default": self.background_default,
            "speed": self.speed,
            "inputs": ["text", "image"],
            "max_refs": self.max_refs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: &str = include_str!("../models.ini");

    #[test]
    fn the_shipped_catalog_lists_the_probed_sizes_within_the_limit() {
        let models = parse(SHIPPED);
        let model = find(&models, "gpt-image-2").unwrap();
        assert_eq!(model.architecture, "openai");
        assert_eq!(model.max_refs, Some(5));
        assert_eq!(model.background("Transparent"), Some("transparent"));
        let res = model.res_default.clone().unwrap();
        for aspect in model.aspects.iter().filter(|a| *a != "auto") {
            let (w, h) = model
                .size_of(&res, aspect)
                .unwrap_or_else(|| panic!("{aspect}"));
            let wanted = ratio(aspect).unwrap();
            assert!(
                ((w as f64 / h as f64) / wanted - 1.0).abs() < 0.01,
                "{aspect}"
            );
            assert!(w * h <= 1_572_864 + 1024, "{aspect} {w}x{h} over 1.57 MP");
        }
        assert_eq!(model.size_of(&res, "16:9"), Some((1672, 941)));
        assert_eq!(model.size_of(&res, "auto"), None);
        assert_eq!(model.aspect_default.as_deref(), Some("auto"));
        assert_eq!(model.nearest_aspect(1920, 1080), Some("16:9"));
        assert_eq!(model.nearest_aspect(1000, 1010), Some("1:1"));
        assert_eq!(model.to_json()["sizes"][&res]["2:3"], "1024x1536");
    }
}
