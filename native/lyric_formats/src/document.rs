use serde_json::{Map, Value};

use crate::metadata::{apply_metadata, read_metadata, read_object, write_metadata};
use crate::style::{format_emphasis, parse_emphasis, whitespace, StyleSpan};
use crate::{
    format_ruby, parse_ruby, scan_lrcx, write_lrcx, LrcxRecord, Metadata, MoraCue, PreparedLine,
    PreparedSegment, RubySpan, TimedLine,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LyricSegment {
    pub start: f64,
    pub end: Option<f64>,
    pub text: String,
    pub ruby: Option<String>,
    pub ruby_source: Option<String>,
    pub ruby_spans: Vec<(usize, usize, String)>,
    pub mora_cues: Vec<MoraCue>,
    pub visual_line: usize,
    pub instant: bool,
    pub needs_timing_review: bool,
}

impl LyricSegment {
    pub fn new(start: f64, text: String) -> Self {
        Self {
            start,
            text,
            ..Self::default()
        }
    }

    pub fn authored_ruby(&self) -> Vec<(usize, usize, &str)> {
        if self.ruby_spans.is_empty() {
            self.ruby
                .as_deref()
                .filter(|value| {
                    !value.is_empty() && self.ruby_source.as_deref() != Some("generated")
                })
                .map(|reading| vec![(0, self.text.chars().count(), reading)])
                .unwrap_or_default()
        } else {
            self.ruby_spans
                .iter()
                .map(|(a, b, reading)| (*a, *b, reading.as_str()))
                .collect()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LyricLine {
    pub start: f64,
    pub end: Option<f64>,
    pub end_inferred: bool,
    pub text: String,
    pub segments: Vec<LyricSegment>,
    pub has_karaoke: bool,
    pub is_blockquote: bool,
    pub style_spans: Vec<StyleSpan>,
    pub translation_lines: Vec<usize>,
    pub reading_groups: Vec<(usize, usize)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LyricDocument {
    pub lines: Vec<LyricLine>,
    pub metadata: Metadata,
}

fn line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn split_chunk<'a>(
    text: &'a str,
    spans: Vec<RubySpan>,
    karaoke: bool,
) -> Vec<(&'a str, Vec<RubySpan>)> {
    if text.is_empty() {
        return Vec::new();
    }
    if !karaoke || !text.contains('\n') {
        return vec![(text, spans)];
    }
    let mut pieces = Vec::new();
    let mut chars = text.char_indices().enumerate().peekable();
    let (mut start, mut first) = (0, 0);
    let mut add = |part: &'a str, first: usize, last: usize| {
        if !part.is_empty() {
            let local = spans
                .iter()
                .filter_map(|span| {
                    let a = span.start.max(first);
                    let b = span.end.min(last);
                    (a < b).then(|| RubySpan {
                        start: a - first,
                        end: b - first,
                        reading: span.reading.clone(),
                        cues: span.cues.clone(),
                    })
                })
                .collect();
            pieces.push((part, local));
        }
    };
    while let Some((mut index, (mut byte, mut ch))) = chars.next() {
        if !line_break(ch) {
            continue;
        }
        if ch == '\r' && chars.peek().is_some_and(|&(_, (_, next))| next == '\n') {
            (index, (byte, ch)) = chars.next().unwrap();
        }
        let end = byte + ch.len_utf8();
        if ch == '\n' {
            add(&text[start..byte], first, index);
            add(&text[byte..end], index, index);
        } else {
            add(&text[start..end], first, index + 1);
        }
        start = end;
        first = index + 1;
    }
    if start < text.len() {
        add(&text[start..], first, first + text[start..].chars().count());
    }
    pieces
}

fn assemble_line(line: TimedLine) -> Option<LyricLine> {
    let mut segments: Vec<(LyricSegment, Vec<RubySpan>)> = Vec::new();
    let mut visual_line = 0;
    let mut boundary = 0;
    let mut cuts = Vec::new();
    let mut markup = String::new();
    for (start, raw) in line.chunks {
        if raw.is_empty() {
            if let Some((last, _)) = segments.last_mut() {
                last.end.get_or_insert(start);
                continue;
            }
        }
        let instant = raw.strip_prefix("<instant>");
        let (text, annotations) = parse_ruby(instant.unwrap_or(&raw), start, line.has_mora)?;
        for (part, ruby) in split_chunk(&text, annotations, line.has_karaoke) {
            let segment = LyricSegment {
                start,
                text: part.into(),
                visual_line,
                instant: instant.is_some(),
                ..LyricSegment::default()
            };
            segments.push((segment, ruby));
            markup.push_str(part);
            visual_line += usize::from(part == "\n");
            boundary += part.chars().count();
            cuts.push(boundary);
        }
    }
    let (text, style_spans, offsets) = parse_emphasis(&markup, &cuts);
    let bytes: Vec<_> = text
        .char_indices()
        .map(|(index, _)| index)
        .chain([text.len()])
        .collect();
    let mut visible_segments: Vec<LyricSegment> = Vec::new();
    let mut source = 0;
    let mut formatting_end = None;
    for ((mut segment, ruby), end) in segments.into_iter().zip(cuts) {
        let start = offsets[source];
        let length = offsets[end] - start;
        let whole_ruby =
            matches!(ruby.as_slice(), [span] if span.start == 0 && span.end == end - source);
        segment.text = text[bytes[start]..bytes[start + length]].into();
        for span in ruby {
            let a = offsets[source + span.start] - start;
            let b = offsets[source + span.end] - start;
            if a < b && !span.reading.is_empty() {
                segment.ruby_spans.push((a, b, span.reading));
                if a == 0 && b == length {
                    segment.mora_cues = span.cues;
                }
            }
        }
        if whole_ruby || !segment.mora_cues.is_empty() {
            if let [(0, end, reading)] = segment.ruby_spans.as_slice() {
                if *end == length {
                    segment.ruby = Some(reading.clone());
                    segment.ruby_source = Some("manual".into());
                }
            }
        }
        source = end;
        if !segment.text.is_empty() {
            visible_segments.push(segment);
            formatting_end = None;
        } else if let Some(previous) = visible_segments.last_mut() {
            previous.end.get_or_insert(segment.start);
            formatting_end = Some(segment.start);
        }
    }
    if let (Some(end), Some(last)) = (line.end, visible_segments.last_mut()) {
        last.end.get_or_insert(end);
    }
    Some(LyricLine {
        start: line.start,
        end: line.end.or(formatting_end),
        text,
        segments: visible_segments,
        has_karaoke: line.has_karaoke,
        is_blockquote: line.is_quote,
        style_spans,
        translation_lines: line.translation_rows,
        ..LyricLine::default()
    })
}

impl LyricDocument {
    pub fn parse_lrc(source: &str, infer_ends: bool) -> Option<Self> {
        let source = source.trim_start_matches('\u{feff}');
        for line in source.split('\n').map(|line| line.trim_matches(whitespace)) {
            if line.eq_ignore_ascii_case("[format:lrcx]") {
                return Self::parse_lrcx(source, infer_ends);
            }
            if line.is_empty() {
                continue;
            }
            let tag = line.strip_prefix('[').and_then(|rest| rest.chars().next());
            if tag.is_some_and(|ch| !ch.is_ascii()) {
                return None;
            }
            if !tag.is_some_and(|ch| ch.is_ascii_alphabetic()) {
                break;
            }
        }
        let lines = crate::parse_lrc(source.split(['\n', '\r']))?
            .into_iter()
            .map(|(start, text)| LyricLine {
                start,
                text: text.into(),
                ..LyricLine::default()
            })
            .collect();
        Some(Self {
            lines,
            metadata: read_metadata(source)?,
        })
    }

    pub fn parse_lrcx(source: &str, infer_ends: bool) -> Option<Self> {
        let mut lines = Vec::new();
        let mut reading_groups = Map::<String, Value>::new();
        let mut line_ends = Map::<String, Value>::new();
        for record in scan_lrcx(source)? {
            match record {
                LrcxRecord::ReadingGroups(value) => read_object(value, &mut reading_groups)?,
                LrcxRecord::LineEnds(value) => read_object(value, &mut line_ends)?,
                LrcxRecord::Line(line) => lines.push(assemble_line(line)?),
            }
        }
        apply_metadata(&mut lines, reading_groups, line_ends);
        if infer_ends {
            let mut timeline: Vec<_> = (0..lines.len()).collect();
            timeline.sort_by(|&a, &b| lines[a].start.total_cmp(&lines[b].start));
            for pair in timeline.windows(2) {
                let end = lines[pair[1]].start;
                let lyric = &mut lines[pair[0]];
                if lyric.end.is_none() {
                    lyric.end = Some(end);
                    lyric.end_inferred = true;
                }
            }
        }
        Some(Self {
            lines,
            metadata: read_metadata(source)?,
        })
    }

    pub fn serialize_lrcx(&self) -> Option<String> {
        let mut output = String::new();
        write_metadata(&mut output, &self.lines, &self.metadata)?;
        for line in &self.lines {
            let fallback;
            let segments = if line.segments.is_empty() {
                fallback = [LyricSegment::new(line.start, line.text.clone())];
                &fallback[..]
            } else {
                &line.segments
            };
            let mut offset = 0;
            let mut row = 0;
            let mut markup = Vec::with_capacity(segments.len());
            for segment in segments {
                if segment.text.is_empty() {
                    markup.push((String::new(), false, false));
                    continue;
                }
                let length = segment.text.chars().count();
                let (has_mora, markers) = format_ruby(
                    length,
                    segment.start,
                    segment
                        .authored_ruby()
                        .into_iter()
                        .map(|(a, b, reading)| (a as i64, b as i64, reading))
                        .collect(),
                    &segment.mora_cues,
                )?;
                let styled = format_emphasis(&segment.text, &line.style_spans, offset, &markers);
                offset += length;
                let is_break = styled == "\n";
                let mut encoded = String::with_capacity(styled.len());
                for ch in styled.chars() {
                    if ch == '\n' {
                        row += 1;
                        encoded.push_str(if line.translation_lines.contains(&row) {
                            r"{\nt}"
                        } else {
                            r"{\n}"
                        });
                    } else {
                        encoded.push(ch);
                    }
                }
                markup.push((encoded, is_break, has_mora));
            }
            write_lrcx(
                &mut output,
                &PreparedLine {
                    start: line.start,
                    end: line.end,
                    is_quote: line.is_blockquote,
                    has_karaoke: line.has_karaoke,
                    segments: segments
                        .iter()
                        .zip(&markup)
                        .map(|(segment, (text, is_break, has_mora))| PreparedSegment {
                            start: segment.start,
                            end: segment.end,
                            markup: text,
                            instant: segment.instant,
                            is_break: *is_break,
                            has_mora: *has_mora,
                            source_is_newline: segment.text == "\n",
                            empty: segment.text.is_empty(),
                        })
                        .collect(),
                },
            );
        }
        Some(output)
    }

    pub fn serialize_lrc(&self) -> String {
        let rows = self
            .lines
            .iter()
            .map(|line| (line.start, line.text.as_str()));
        crate::write_lrc(&lrc_header(self.metadata.generation_mode.as_deref()), rows)
    }
}

pub(crate) fn lrc_header(mode: Option<&str>) -> String {
    mode.and_then(crate::generation_mode)
        .map(|mode| format!("[g:{mode}]\n"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrcx_document_keeps_source_order_and_distinguishes_authored_and_inferred_ends() {
        let source = concat!(
            "[format:LRCX]\n[offset:-125]\n[g:jyut]\n",
            "[line_ends:{\"0\":4000}]\n[reading_groups:{\"0\":[[0,2,\"連帯\"]]}]\n",
            "[00:03.000]連帯\n",
            "[00:01.000]> **{音|お<00:01.250><00:01.500>と}**<00:02.000>\n",
            "[00:02.000]Middle\n",
        );
        let document = LyricDocument::parse_lrcx(source, true).unwrap();
        assert_eq!(
            document
                .lines
                .iter()
                .map(|line| (line.start, line.end, line.end_inferred))
                .collect::<Vec<_>>(),
            [
                (3.0, Some(4.0), false),
                (1.0, Some(2.0), false),
                (2.0, Some(3.0), true)
            ],
        );
        assert_eq!(document.lines[0].reading_groups, [(0, 2)]);
        assert_eq!(
            document.lines[1].segments[0].mora_cues,
            [(1, 0.25), (1, 0.5)]
        );
        assert_eq!(
            document.metadata.generation_mode.as_deref(),
            Some("jyutping")
        );
        assert_eq!(document.metadata.offset_ms, -125.0);
        let saved = document.serialize_lrcx().unwrap();
        assert_eq!(LyricDocument::parse_lrcx(&saved, true), Some(document));
    }
}
