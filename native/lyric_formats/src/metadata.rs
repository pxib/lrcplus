use std::fmt::Write;

use serde_json::{Map, Value};

use crate::{document::LyricLine, style::whitespace};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metadata {
    pub offset_ms: f64,
    pub generation_mode: Option<String>,
}

pub fn generation_mode(value: &str) -> Option<String> {
    let value = value.trim_matches(whitespace).to_lowercase();
    if !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"_.-".contains(&ch))
    {
        return None;
    }
    Some(if value == "jyut" {
        "jyutping".into()
    } else {
        value
    })
}

pub fn read_metadata(source: &str) -> Option<Metadata> {
    let mut offset = None;
    let mut mode = None;
    for line in source.trim_start_matches('\u{feff}').split(['\n', '\r']) {
        let Some((key, value)) = line
            .trim_matches(whitespace)
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
            .and_then(|line| line.split_once(':'))
        else {
            continue;
        };
        if offset.is_none() && key.eq_ignore_ascii_case("offset") {
            let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
            let decimal =
                |part: &str| !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit());
            if digits
                .split_once('.')
                .map_or_else(|| decimal(digits), |(a, b)| decimal(a) && decimal(b))
            {
                let number = value.parse::<f64>().ok()?;
                if !number.is_finite() {
                    return None;
                }
                offset = Some(number);
            } else if !digits.is_ascii() {
                // Preserve files with Unicode decimal digits through the compatibility codec.
                return None;
            }
        } else if mode.is_none()
            && key.eq_ignore_ascii_case("g")
            && value == value.trim_matches(whitespace)
        {
            if !value.is_ascii() {
                return None;
            }
            mode = generation_mode(value);
        }
        if offset.is_some() && mode.is_some() {
            break;
        }
    }
    Some(Metadata {
        offset_ms: offset.unwrap_or(0.0),
        generation_mode: mode,
    })
}

pub(crate) fn read_object(input: &str, target: &mut Map<String, Value>) -> Option<()> {
    // Python accepts some extended JSON syntax. An unsupported value leaves
    // the compatibility parser responsible for the document.
    if let Value::Object(parsed) = serde_json::from_str(input).ok()? {
        *target = parsed;
    }
    Some(())
}

pub fn valid_reading_groups(
    text: &[char],
    groups: impl IntoIterator<Item = (usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut groups: Vec<_> = groups
        .into_iter()
        .filter(|&(a, b)| a < b && b <= text.len() && !text[a..b].iter().copied().any(whitespace))
        .collect();
    groups.sort_unstable();
    let mut end = 0;
    groups.retain(|&(a, b)| {
        if a < end {
            return false;
        }
        end = b;
        true
    });
    groups
}

pub(crate) fn apply_metadata(
    lines: &mut [LyricLine],
    reading_groups: Map<String, Value>,
    line_ends: Map<String, Value>,
) {
    for (index, lyric) in lines.iter_mut().enumerate() {
        let key = index.to_string();
        if !lyric.has_karaoke {
            if let Some(end) = line_ends
                .get(&key)
                .and_then(nonnegative_integer)
                .filter(|&end| end < 10_u64.pow(15))
            {
                let end = end as f64 / 1000.0;
                if end >= lyric.start {
                    lyric.end = Some(end);
                }
            }
        }
        let Some(groups) = reading_groups.get(&key).and_then(Value::as_array) else {
            continue;
        };
        let text: Vec<_> = lyric.text.chars().collect();
        let candidates = groups.iter().filter_map(|entry| {
            let [a, b, value] = entry.as_array()?.as_slice() else {
                return None;
            };
            let a: usize = nonnegative_integer(a)?.try_into().ok()?;
            let b: usize = nonnegative_integer(b)?.try_into().ok()?;
            text.get(a..b)?
                .iter()
                .copied()
                .eq(value.as_str()?.chars())
                .then_some((a, b))
        });
        lyric.reading_groups = valid_reading_groups(&text, candidates);
    }
}

fn nonnegative_integer(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_i64()?.try_into().ok())
}

pub(crate) fn write_metadata(
    output: &mut String,
    lines: &[LyricLine],
    metadata: &Metadata,
) -> Option<()> {
    output.push_str("[format:LRCX]\n[version:1]\n");
    let mut group_entries = Vec::new();
    let mut end_entries = Vec::new();
    for (index, lyric) in lines.iter().enumerate() {
        if !lyric.reading_groups.is_empty() {
            let text: Vec<_> = lyric.text.chars().collect();
            let groups: Vec<_> = valid_reading_groups(&text, lyric.reading_groups.iter().copied())
                .into_iter()
                .map(|(a, b)| (a, b, text[a..b].iter().collect::<String>()))
                .collect();
            // The format keeps an entry even if its submitted groups were invalid.
            group_entries.push(format!(
                "\"{index}\":{}",
                serde_json::to_string(&groups).ok()?
            ));
        }
        if let Some(end) = lyric
            .end
            .filter(|&end| !lyric.has_karaoke && !lyric.end_inferred && end >= lyric.start)
        {
            let milliseconds = end * 1000.0;
            if !milliseconds.is_finite() {
                return None;
            }
            end_entries.push(format!(
                "\"{index}\":{}",
                milliseconds.round_ties_even() as i64
            ));
        }
    }
    if !group_entries.is_empty() {
        let _ = writeln!(output, "[reading_groups:{{{}}}]", group_entries.join(","));
    }
    if !end_entries.is_empty() {
        let _ = writeln!(output, "[line_ends:{{{}}}]", end_entries.join(","));
    }
    if let Some(mode) = metadata
        .generation_mode
        .as_deref()
        .and_then(generation_mode)
    {
        let _ = writeln!(output, "[g:{mode}]");
    }
    if metadata.offset_ms.abs() > 0.0001 {
        let _ = writeln!(output, "[offset:{:.0}]", metadata.offset_ms);
    }
    Some(())
}
