use std::fs;
use std::path::{Path, PathBuf};

use lrcplus_lyric_formats_v1::LyricDocument;

pub fn is_lrc(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lrc"))
}

pub struct TimedSource {
    pub text: String,
    pub document: LyricDocument,
}

impl TimedSource {
    pub fn load(path: &Path) -> Result<Self, String> {
        let lrc = is_lrc(path);
        if !lrc
            && !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lrcx"))
        {
            return Err("Choose a .lrcx or .lrc file.".into());
        }
        let bytes = fs::read(path)
            .map_err(|error| format!("Could not read {}. {error}", path.display()))?;
        let text = decode(bytes).ok_or_else(|| {
            format!(
                "{} is not valid UTF-8 or UTF-16 with a BOM.",
                path.display()
            )
        })?;
        let document = if lrc {
            LyricDocument::parse_lrc(&text, false)
        } else {
            LyricDocument::parse_lrcx(&text, false)
        }
        .ok_or_else(|| format!("Could not parse timed lyrics in {}.", path.display()))?;
        Ok(Self { text, document })
    }

    pub fn tag(&self, name: &str) -> Option<&str> {
        self.text
            .trim_start_matches('\u{feff}')
            .lines()
            .find_map(|line| {
                let (key, value) = line
                    .trim()
                    .strip_prefix('[')?
                    .strip_suffix(']')?
                    .split_once(':')?;
                let value = value.trim();
                (key.eq_ignore_ascii_case(name) && !value.is_empty()).then_some(value)
            })
    }
}

fn decode(bytes: Vec<u8>) -> Option<String> {
    let endian = match bytes.get(..2) {
        Some([0xff, 0xfe]) => u16::from_le_bytes,
        Some([0xfe, 0xff]) => u16::from_be_bytes,
        _ => return String::from_utf8(bytes).ok(),
    };
    let chunks = bytes[2..].chunks_exact(2);
    if !chunks.remainder().is_empty() {
        return None;
    }
    char::decode_utf16(chunks.map(|pair| endian([pair[0], pair[1]])))
        .collect::<Result<String, _>>()
        .ok()
}

pub fn matching_lyrics(audio: &Path) -> Result<Option<PathBuf>, String> {
    for extension in ["lrcx", "lrc"] {
        let candidate = audio.with_extension(extension);
        match candidate.try_exists() {
            Ok(true) => return Ok(Some(candidate)),
            Ok(false) => {}
            Err(error) => return Err(format!("Could not check {}. {error}", candidate.display())),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn accepts_utf16_lyrics_in_both_byte_orders() {
        for (bom, encode) in [
            ([0xff, 0xfe], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([0xfe, 0xff], u16::to_be_bytes),
        ] {
            let text = "[00:02.000]歌🎵";
            let bytes = bom
                .into_iter()
                .chain(text.encode_utf16().flat_map(encode))
                .collect();
            assert_eq!(decode(bytes).as_deref(), Some(text));
        }
    }
}
