//! Binary representation exchanged with the host editor.

use std::collections::HashMap;

use crate::{
    count, format_emphasis, merge_lines, optional_time, parse_emphasis, read_metadata,
    shift_timing, split_line, text, write_cues, LyricDocument, LyricLine, LyricSegment, Metadata,
    Reader, StyleSpan,
};

fn optional_text(output: &mut Vec<u8>, value: Option<&str>) -> Option<()> {
    output.push(u8::from(value.is_some()));
    if let Some(value) = value {
        text(output, value)?;
    }
    Some(())
}

fn read_optional_text<'a>(input: &mut Reader<'a>) -> Option<Option<&'a str>> {
    if input.flags()? != 0 {
        Some(Some(input.text()?))
    } else {
        Some(None)
    }
}

fn write_styles(output: &mut Vec<u8>, styles: &[StyleSpan]) -> Option<()> {
    count(output, styles.len())?;
    for span in styles {
        count(output, span.start)?;
        count(output, span.end)?;
        output.push(span.flags);
    }
    Some(())
}

fn read_styles(input: &mut Reader) -> Option<Vec<StyleSpan>> {
    (0..input.count()?)
        .map(|_| {
            Some(StyleSpan {
                start: input.count()?,
                end: input.count()?,
                flags: input.flags()? & 15,
            })
        })
        .collect()
}

fn read_segment(input: &mut Reader) -> Option<LyricSegment> {
    let start = input.time()?;
    let end = input.optional_time()?;
    let flags = input.flags()?;
    let visual_line = input.count()?;
    let text = input.text()?.into();
    let ruby = read_optional_text(input)?.map(str::to_owned);
    let ruby_source = read_optional_text(input)?.map(str::to_owned);
    let ruby_spans = (0..input.count()?)
        .map(|_| Some((input.count()?, input.count()?, input.text()?.into())))
        .collect::<Option<_>>()?;
    let mora_cues = input.cues()?;
    Some(LyricSegment {
        start,
        end,
        instant: flags & 1 != 0,
        needs_timing_review: flags & 2 != 0,
        visual_line,
        text,
        ruby,
        ruby_source,
        ruby_spans,
        mora_cues,
    })
}

fn write_segment(output: &mut Vec<u8>, segment: &LyricSegment) -> Option<()> {
    output.extend(segment.start.to_le_bytes());
    optional_time(output, segment.end);
    output.push(u8::from(segment.instant) | (u8::from(segment.needs_timing_review) << 1));
    count(output, segment.visual_line)?;
    text(output, &segment.text)?;
    optional_text(output, segment.ruby.as_deref())?;
    optional_text(output, segment.ruby_source.as_deref())?;
    count(output, segment.ruby_spans.len())?;
    for (a, b, reading) in &segment.ruby_spans {
        count(output, *a)?;
        count(output, *b)?;
        text(output, reading)?;
    }
    write_cues(output, &segment.mora_cues)
}

fn read_line(input: &mut Reader) -> Option<LyricLine> {
    let start = input.time()?;
    let end = input.optional_time()?;
    let flags = input.flags()?;
    let text = input.text()?.into();
    let style_spans = read_styles(input)?;
    let translation_lines = (0..input.count()?)
        .map(|_| input.count())
        .collect::<Option<_>>()?;
    let reading_groups = (0..input.count()?)
        .map(|_| Some((input.count()?, input.count()?)))
        .collect::<Option<_>>()?;
    let segments = (0..input.count()?)
        .map(|_| read_segment(input))
        .collect::<Option<_>>()?;
    Some(LyricLine {
        start,
        end,
        has_karaoke: flags & 1 != 0,
        is_blockquote: flags & 2 != 0,
        end_inferred: flags & 4 != 0,
        text,
        style_spans,
        translation_lines,
        reading_groups,
        segments,
    })
}

fn write_line(output: &mut Vec<u8>, line: &LyricLine) -> Option<()> {
    output.extend(line.start.to_le_bytes());
    optional_time(output, line.end);
    output.push(
        u8::from(line.has_karaoke)
            | (u8::from(line.is_blockquote) << 1)
            | (u8::from(line.end_inferred) << 2),
    );
    text(output, &line.text)?;
    write_styles(output, &line.style_spans)?;
    count(output, line.translation_lines.len())?;
    for &row in &line.translation_lines {
        count(output, row)?;
    }
    count(output, line.reading_groups.len())?;
    for &(a, b) in &line.reading_groups {
        count(output, a)?;
        count(output, b)?;
    }
    count(output, line.segments.len())?;
    for segment in &line.segments {
        write_segment(output, segment)?;
    }
    Some(())
}

fn read_lines(input: &mut Reader) -> Option<Vec<LyricLine>> {
    (0..input.count()?).map(|_| read_line(input)).collect()
}

fn write_lines(output: &mut Vec<u8>, lines: &[LyricLine]) -> Option<()> {
    count(output, lines.len())?;
    for line in lines {
        write_line(output, line)?;
    }
    Some(())
}

fn write_metadata(output: &mut Vec<u8>, metadata: &Metadata) -> Option<()> {
    output.extend(metadata.offset_ms.to_le_bytes());
    optional_text(output, metadata.generation_mode.as_deref())
}

pub(super) fn transform(operation: u8, input: &mut Reader, output: &mut Vec<u8>) -> Option<()> {
    match operation {
        8 | 17 => {
            let infer_ends = input.flags()? != 0;
            let source = input.text()?;
            let document = if operation == 8 {
                LyricDocument::parse_lrcx(source, infer_ends)
            } else {
                LyricDocument::parse_lrc(source, infer_ends)
            }?;
            write_metadata(output, &document.metadata)?;
            write_lines(output, &document.lines)?;
        }
        9 => {
            let metadata = Metadata {
                offset_ms: input.time()?,
                generation_mode: read_optional_text(input)?.map(str::to_owned),
            };
            let lines = read_lines(input)?;
            *output = LyricDocument { lines, metadata }
                .serialize_lrcx()?
                .into_bytes();
        }
        10 => {
            let metadata = read_metadata(input.text()?)?;
            write_metadata(output, &metadata)?;
        }
        11 => {
            let position = input.count()?;
            let end = input.optional_time()?;
            let mut readings = HashMap::new();
            for _ in 0..input.count()? {
                let key = (input.text()?, input.text()?, input.count()?, input.count()?);
                readings.insert(key, read_optional_text(input)?);
            }
            let line = read_line(input)?;
            let (left, right) = split_line(&line, position, end, |base, reading, a, b| {
                readings
                    .get(&(base, reading, a, b))
                    .map(|piece| piece.map(str::to_owned))
            })?;
            write_line(output, &left)?;
            write_line(output, &right)?;
        }
        12 => {
            let separator = input.text()?;
            let line = merge_lines(read_lines(input)?, separator)?;
            write_line(output, &line)?;
        }
        13 => {
            let delta = input.time()?;
            let (first, last) = (input.count()?, input.count()?);
            let lines = shift_timing(read_lines(input)?, delta, first, last)?;
            write_lines(output, &lines)?;
        }
        14 => {
            let source = input.text()?;
            let cuts = (0..input.count()?)
                .map(|_| input.count())
                .collect::<Option<Vec<_>>>()?;
            let (visible, styles, offsets) = parse_emphasis(source, &cuts);
            text(output, &visible)?;
            write_styles(output, &styles)?;
            count(output, offsets.len())?;
            for position in offsets {
                count(output, position)?;
            }
        }
        15 => {
            let source = input.text()?;
            let offset = input.count()?;
            let styles = read_styles(input)?;
            *output = format_emphasis(source, &styles, offset, &[]).into_bytes();
        }
        16 => {
            let header = crate::document::lrc_header(read_optional_text(input)?);
            let lines = (0..input.count()?)
                .map(|_| Some((input.time()?, input.text()?)))
                .collect::<Option<Vec<_>>>()?;
            *output = crate::write_lrc(&header, lines).into_bytes();
        }
        18 => {
            let offset = input.time()?;
            let duration = input.optional_time()?;
            let issues = crate::validate_timing(&read_lines(input)?, duration, offset);
            count(output, issues.len())?;
            for (index, message) in issues {
                count(output, index)?;
                text(output, &message)?;
            }
        }
        _ => return None,
    }
    Some(())
}
