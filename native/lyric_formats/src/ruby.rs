use std::borrow::Cow;

use crate::{parse::tags, write::timestamp};

pub type MoraCue = (usize, f64);

#[derive(Debug, PartialEq)]
pub struct RubySpan {
    pub start: usize,
    pub end: usize,
    pub reading: String,
    pub cues: Vec<MoraCue>,
}

pub(crate) fn ruby_at(input: &str, start: usize) -> Option<(usize, &str, &str)> {
    let rest = &input[start + 1..];
    let end = rest.find(['{', '}'])?;
    if rest.as_bytes()[end] != b'}' {
        return None;
    }
    let (base, reading) = rest[..end].split_once('|')?;
    if base.is_empty() || reading.is_empty() {
        return None;
    }
    Some((start + end + 2, base, reading))
}

/// Strip cue tags and record their offsets in Unicode scalar values.
pub fn parse_mora(input: &str, start: f64) -> Option<(String, Vec<MoraCue>)> {
    let mut reading = String::new();
    let mut cues: Vec<MoraCue> = Vec::new();
    let (mut cursor, mut offset) = (0, 0);
    let mut previous = start;
    let mut valid = true;
    for tag in tags(input, '<', '>')? {
        let part = &input[cursor..tag.start];
        reading.push_str(part);
        offset += part.chars().count();
        if cues.is_empty() && part.is_empty() {
            valid = tag.seconds >= start;
        } else {
            let pause = offset > 0 && (cues.len() < 2 || cues[cues.len() - 2].0 != offset);
            valid &= (!part.is_empty() || pause) && tag.seconds > previous;
        }
        cues.push((offset, tag.seconds - start));
        previous = tag.seconds;
        cursor = tag.end;
    }
    let tail = &input[cursor..];
    reading.push_str(tail);
    if !valid || tail.is_empty() {
        cues.clear();
    }
    Some((reading, cues))
}

/// Decode inline furigana before the editor removes emphasis from the base text.
pub fn parse_ruby(input: &str, start: f64, has_mora: bool) -> Option<(String, Vec<RubySpan>)> {
    let input = if input.contains(r"{\n}") {
        Cow::Owned(input.replace(r"{\n}", "\n"))
    } else {
        Cow::Borrowed(input)
    };
    if !input.contains('{') {
        return Some((input.into_owned(), Vec::new()));
    }
    let mut text = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let (mut cursor, mut offset) = (0, 0);
    for (begin, _) in input.match_indices('{') {
        if begin < cursor {
            continue;
        }
        let Some((end, base, raw_reading)) = ruby_at(&input, begin) else {
            continue;
        };
        let literal = &input[cursor..begin];
        text.push_str(literal);
        text.push_str(base);
        offset += literal.chars().count();
        let span_end = offset + base.chars().count();
        let (reading, cues) = if has_mora {
            parse_mora(raw_reading, start)?
        } else {
            (raw_reading.to_owned(), Vec::new())
        };
        spans.push(RubySpan {
            start: offset,
            end: span_end,
            reading,
            cues,
        });
        offset = span_end;
        cursor = end;
    }
    text.push_str(&input[cursor..]);
    Some((text, spans))
}

pub fn format_mora(reading: &str, start: f64, cues: &[MoraCue]) -> Option<String> {
    if cues.is_empty() {
        return Some(reading.to_owned());
    }
    let boundaries: Vec<_> = reading
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(reading.len()))
        .collect();
    let mut output = String::new();
    let mut cursor = 0;
    for &(offset, elapsed) in cues {
        let &end = boundaries.get(offset)?;
        output.push_str(reading.get(cursor..end)?);
        timestamp(&mut output, start + elapsed, '<', '>');
        cursor = end;
    }
    output.push_str(&reading[cursor..]);
    Some(output)
}

/// Return the annotations to insert around characters of the styled base text.
pub fn format_ruby(
    length: usize,
    start: f64,
    mut spans: Vec<(i64, i64, &str)>,
    cues: &[MoraCue],
) -> Option<(bool, Vec<(usize, usize, String)>)> {
    let has_mora =
        !cues.is_empty() && matches!(spans.as_slice(), [(0, end, _)] if *end == length as i64);
    spans.sort_unstable();
    let mut cursor = 0;
    let mut result = Vec::new();
    for (from, to, reading) in spans {
        let from = cursor.max(from.max(0) as usize);
        let to = length.min(to.max(0) as usize);
        if from < to {
            let mut closing = String::from("|");
            if has_mora {
                closing.push_str(&format_mora(reading, start, cues)?);
            } else {
                closing.push_str(reading);
            }
            closing.push('}');
            result.push((from, to - 1, closing));
            cursor = to;
        }
    }
    Some((has_mora, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn furigana_positions_use_code_points_and_keep_paired_pause_cues() {
        let (text, spans) =
            parse_ruby("🎵e\u{301}{音|お🎵<00:01.250><00:01.500>と}", 1.0, true).unwrap();
        assert_eq!(text, "🎵e\u{301}音");
        assert_eq!((spans[0].start, spans[0].end), (3, 4));
        assert_eq!(spans[0].reading, "お🎵と");
        assert_eq!(spans[0].cues, [(2, 0.25), (2, 0.5)]);
        assert_eq!(
            format_mora(&spans[0].reading, 1.0, &spans[0].cues).as_deref(),
            Some("お🎵<00:01.250><00:01.500>と")
        );
    }

    #[test]
    fn invalid_pause_sequences_leave_the_reading_without_cues() {
        for source in [
            "お<00:01.250><00:01.500><00:01.750>と",
            "お<00:01.500><00:01.250>と",
            "おと<00:01.500>",
            "<00:00.900>おと",
        ] {
            assert_eq!(parse_mora(source, 1.0), Some(("おと".into(), vec![])));
        }
    }
}
