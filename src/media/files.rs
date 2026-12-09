//! Saving results, `--output` rules and names, and reading `--image` sources.

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use crate::auth::oauth::{hex, random_bytes};
use crate::errors::{Error, Result};
use crate::fsutil;

/// The largest source image read or downloaded.
pub const MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;

/// A random (version 4) UUID: a saved image's name (the API returns no id).
pub fn random_uuid() -> String {
    let mut bytes = random_bytes::<16>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// `--output`: a directory (existing, ending in a separator, or with no
/// extension) gets `default_name`; a file path keeps its name, with the
/// extension of what came back and `_<n>` for the second and later images.
pub fn target_path(output: &Path, default_name: &str, ext: &str, index: Option<usize>) -> PathBuf {
    let text = output.to_string_lossy();
    let is_dir = output.is_dir()
        || text.ends_with('/')
        || text.ends_with('\\')
        || output.extension().is_none();
    if is_dir {
        return output.join(default_name);
    }
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let suffix = index.map(|i| format!("_{i}")).unwrap_or_default();
    output.with_file_name(format!("{stem}{suffix}.{ext}"))
}

pub fn sidecar_path(media: &Path) -> PathBuf {
    media.with_extension("json")
}

pub fn save_bytes(path: &Path, data: &[u8]) -> Result<PathBuf> {
    fsutil::atomic_write(path, data)?;
    Ok(path.to_path_buf())
}

pub fn decode_b64(value: &str) -> Result<Vec<u8>> {
    BASE64
        .decode(value.trim())
        .map_err(|e| Error::general(format!("OpenAI returned unreadable image data: {e}")))
}

/// The image type from its first bytes.
pub fn sniff(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(("image/png", "png")),
        [0xff, 0xd8, 0xff, ..] => Some(("image/jpeg", "jpg")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => {
            Some(("image/webp", "webp"))
        }
        [b'G', b'I', b'F', b'8', ..] => Some(("image/gif", "gif")),
        _ => None,
    }
}

/// A source image: its bytes and MIME type.
pub struct Source {
    pub name: String,
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

impl Source {
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, BASE64.encode(&self.bytes))
    }

    pub fn size(&self) -> Option<(usize, usize)> {
        imagesize::blob_size(&self.bytes)
            .ok()
            .map(|s| (s.width, s.height))
    }
}

/// Reads a local file or downloads an http(s) URL (with `fetch`), and checks
/// it is a PNG, JPEG, WebP or GIF.
pub fn read_source(name: &str, fetch: &dyn Fn(&str) -> Result<Vec<u8>>) -> Result<Source> {
    let bytes = if name.starts_with("https://") || name.starts_with("http://") {
        fetch(name)?
    } else {
        let path = Path::new(name);
        let meta = std::fs::metadata(path)
            .map_err(|_| Error::usage(format!("Image not found: {name}")))?;
        if meta.len() > MAX_SOURCE_BYTES {
            return Err(Error::usage(format!(
                "{name} is larger than {} MB.",
                MAX_SOURCE_BYTES >> 20
            )));
        }
        std::fs::read(path).map_err(|e| Error::usage(format!("Could not read {name}: {e}")))?
    };
    let (mime, _) = sniff(&bytes)
        .ok_or_else(|| Error::usage(format!("{name} is not a PNG, JPEG, WebP or GIF image.")))?;
    Ok(Source {
        name: name.to_string(),
        bytes,
        mime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_names_are_random_v4_uuids() {
        let (a, b) = (random_uuid(), random_uuid());
        assert_ne!(a, b);
        let parts: Vec<usize> = a.split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12]);
        assert_eq!(&a[14..15], "4");
    }

    #[test]
    fn output_targets_follow_the_output_rules() {
        let dir = std::env::temp_dir();
        assert_eq!(target_path(&dir, "n.png", "png", None), dir.join("n.png"));
        assert_eq!(
            target_path(Path::new("out/new"), "n.png", "png", None),
            Path::new("out/new/n.png")
        );
        assert_eq!(
            target_path(Path::new("out/fox.jpg"), "n.png", "png", None),
            Path::new("out/fox.png")
        );
        assert_eq!(
            target_path(Path::new("out/fox.png"), "n.png", "png", Some(2)),
            Path::new("out/fox_2.png")
        );
        assert_eq!(
            sidecar_path(Path::new("out/fox.png")),
            Path::new("out/fox.json")
        );
    }

    #[test]
    fn sources_must_be_images() {
        let dir = std::env::temp_dir().join(format!("gpt-image-src-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a.png");
        let mut bytes = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        bytes.extend([0, 0, 0, 4, 0, 0, 0, 2, 8, 2, 0, 0, 0]);
        std::fs::write(&png, &bytes).unwrap();
        let no_fetch = |_: &str| -> Result<Vec<u8>> { panic!("no download for a file") };
        let source = read_source(&png.to_string_lossy(), &no_fetch).unwrap();
        assert_eq!(source.mime, "image/png");
        assert_eq!(source.size(), Some((4, 2)));
        assert!(source
            .data_url()
            .starts_with("data:image/png;base64,iVBORw0KGgo"));
        std::fs::write(dir.join("a.txt"), b"hello").unwrap();
        assert!(read_source(&dir.join("a.txt").to_string_lossy(), &no_fetch).is_err());
        assert!(read_source("missing.png", &no_fetch).is_err());
        let fetched = read_source("https://example.org/a.png", &|_| Ok(bytes.clone())).unwrap();
        assert_eq!(fetched.name, "https://example.org/a.png");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
