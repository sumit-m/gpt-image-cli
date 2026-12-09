//! One image from Codex's image endpoints: `images/generations`, or
//! `images/edits` with source images. The body is Codex's own; the backend
//! picks the model and quality and ignores `size` (probe, 2026-12), so the
//! size goes into the prompt as a sentence. `background` is honoured.

use serde_json::{json, Value};

use crate::client::CodexClient;
use crate::errors::{Error, Result};
use crate::media::files::{self, Source};

#[derive(Debug, Clone, PartialEq)]
pub struct ImageRequest {
    pub prompt: String,
    pub model: String,
    /// The aspect label and its size; None for `auto`.
    pub size: Option<(String, (u32, u32))>,
    pub background: String,
}

/// What came back for one image.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageResult {
    pub bytes: Vec<u8>,
    pub quality: Option<String>,
    pub background: Option<String>,
    pub usage: Usage,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub input_text_tokens: u64,
    pub input_image_tokens: u64,
    pub output_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_text_tokens += other.input_text_tokens;
        self.input_image_tokens += other.input_image_tokens;
        self.output_tokens += other.output_tokens;
    }
}

/// The sentence that sets the size; measured exact at the catalog's sizes.
pub fn size_sentence(aspect: &str, (w, h): (u32, u32)) -> String {
    format!("Generate the image with a width of {w} pixels and a height of {h} pixels ({aspect} aspect ratio).")
}

/// `<IMAGE_n>` (imagine's and the agent's reference tokens, from 0) as
/// "image n+1", since OpenAI has no token syntax.
pub fn rewrite_references(prompt: &str) -> String {
    let mut out = String::with_capacity(prompt.len());
    let mut rest = prompt;
    while let Some(start) = rest.find("<IMAGE_") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 7..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        match (
            digits.parse::<u32>(),
            after[digits.len()..].starts_with('>'),
        ) {
            (Ok(n), true) if !digits.is_empty() => {
                out.push_str(&format!("image {}", n + 1));
                rest = &after[digits.len() + 1..];
            }
            _ => {
                out.push_str("<IMAGE_");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The prompt sent: references reworded, then the size sentence.
pub fn prompt_sent(request: &ImageRequest) -> String {
    let prompt = rewrite_references(request.prompt.trim());
    match &request.size {
        Some((aspect, size)) => {
            let end = if prompt.ends_with(['.', '!', '?']) {
                " "
            } else {
                ". "
            };
            format!("{prompt}{end}{}", size_sentence(aspect, *size))
        }
        None => prompt,
    }
}

pub fn payload(request: &ImageRequest, sources: &[Source]) -> Value {
    let mut body = json!({
        "prompt": prompt_sent(request),
        "model": request.model,
        "quality": "auto",
        "size": "auto",
        "background": request.background,
    });
    if !sources.is_empty() {
        body["images"] = sources
            .iter()
            .map(|s| json!({"image_url": s.data_url()}))
            .collect();
    }
    body
}

fn count(value: &Value, path: &[&str]) -> u64 {
    path.iter()
        .try_fold(value, |v, key| v.get(*key))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

pub fn parse_usage(usage: &Value) -> Usage {
    let text = count(usage, &["input_tokens_details", "text_tokens"]);
    let image = count(usage, &["input_tokens_details", "image_tokens"]);
    let total_in = count(usage, &["input_tokens"]);
    Usage {
        input_text_tokens: if text + image == 0 { total_in } else { text },
        input_image_tokens: image,
        output_tokens: count(usage, &["output_tokens"]),
    }
}

pub fn parse_result(data: &Value) -> Result<ImageResult> {
    let b64 = data
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("b64_json"))
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::general("OpenAI returned no image data."))?;
    let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
    Ok(ImageResult {
        bytes: files::decode_b64(b64)?,
        quality: text("quality"),
        background: text("background"),
        usage: data.get("usage").map(parse_usage).unwrap_or_default(),
    })
}

/// One image; also returns the response's `x-codex-*` headers.
pub fn create(
    client: &CodexClient,
    request: &ImageRequest,
    sources: &[Source],
) -> Result<(ImageResult, Vec<(String, String)>)> {
    let path = if sources.is_empty() {
        "images/generations"
    } else {
        "images/edits"
    };
    let (data, response) = client.request_json("POST", path, Some(&payload(request, sources)))?;
    Ok((parse_result(&data)?, response.headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ImageRequest {
        ImageRequest {
            prompt: "A red fox".into(),
            model: "gpt-image-2".into(),
            size: Some(("16:9".into(), (1672, 941))),
            background: "opaque".into(),
        }
    }

    #[test]
    fn the_body_is_codexs_with_the_size_in_the_prompt() {
        assert_eq!(
            payload(&request(), &[]),
            json!({
                "prompt": "A red fox. Generate the image with a width of 1672 pixels and a height of 941 pixels (16:9 aspect ratio).",
                "model": "gpt-image-2", "quality": "auto", "size": "auto", "background": "opaque"
            })
        );
        let auto = ImageRequest {
            size: None,
            prompt: "A fox.".into(),
            ..request()
        };
        assert_eq!(payload(&auto, &[])["prompt"], "A fox.");
        let edit = payload(
            &auto,
            &[Source {
                name: "a".into(),
                bytes: b"hi".to_vec(),
                mime: "image/png",
            }],
        );
        assert_eq!(
            edit["images"],
            json!([{"image_url": "data:image/png;base64,aGk="}])
        );
    }

    #[test]
    fn reference_tokens_become_words() {
        assert_eq!(
            rewrite_references("the fox from <IMAGE_0> in <IMAGE_1>'s style"),
            "the fox from image 1 in image 2's style"
        );
        assert_eq!(
            rewrite_references("<IMAGE_x> <IMAGE_12"),
            "<IMAGE_x> <IMAGE_12"
        );
    }

    #[test]
    fn results_carry_the_backends_quality_and_tokens() {
        let data = json!({
            "data": [{"b64_json": "aGk="}], "quality": "low", "background": "opaque",
            "usage": {"input_tokens": 1554, "input_tokens_details": {"image_tokens": 1536, "text_tokens": 18},
                      "output_tokens": 343, "total_tokens": 1897}
        });
        let result = parse_result(&data).unwrap();
        assert_eq!(result.bytes, b"hi");
        assert_eq!(result.quality.as_deref(), Some("low"));
        assert_eq!(
            result.usage,
            Usage {
                input_text_tokens: 18,
                input_image_tokens: 1536,
                output_tokens: 343
            }
        );
        assert_eq!(
            parse_usage(&json!({"input_tokens": 9})).input_text_tokens,
            9
        );
        assert!(parse_result(&json!({"data": []})).is_err());
    }
}
