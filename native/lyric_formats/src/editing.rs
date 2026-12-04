use crate::{style::whitespace, LyricLine, LyricSegment, StyleSpan};

fn newline_count(text: &str) -> usize {
    text.bytes().filter(|&byte| byte == b'\n').count()
}

fn assign_visual_rows(segments: &mut [LyricSegment]) {
    let mut row = 0;
    for segment in segments {
        segment.visual_line = row;
        row += newline_count(&segment.text);
    }
}

fn segment_end(line: &LyricLine, index: usize, fallback: Option<f64>) -> Option<f64> {
    let segment = &line.segments[index];
    segment
        .end
        .or_else(|| {
            line.segments[index + 1..]
                .iter()
                .find(|candidate| {
                    candidate.text != "\n" && candidate.visual_line == segment.visual_line
                })
                .map(|candidate| candidate.start)
        })
        .or(line.end)
        .or(fallback)
}

fn slice_segment(
    segment: &LyricSegment,
    first: usize,
    last: usize,
    resolve_reading: &mut impl FnMut(&str, &str, usize, usize) -> Option<Option<String>>,
) -> Option<LyricSegment> {
    let bytes: Vec<_> = segment
        .text
        .char_indices()
        .map(|(index, _)| index)
        .chain([segment.text.len()])
        .collect();
    let mut sliced = segment.clone();
    if first == 0 && last == bytes.len() - 1 {
        return Some(sliced);
    }
    sliced.text = segment.text[bytes[first]..bytes[last]].into();
    sliced.mora_cues.clear();
    let mut spans = Vec::new();
    for (start, end, reading) in segment.authored_ruby() {
        let a = first.max(start);
        let b = last.min(end);
        if a >= b {
            continue;
        }
        let reading = if (a, b) == (start, end) {
            Some(reading.to_owned())
        } else {
            let base = segment.text.get(*bytes.get(start)?..*bytes.get(end)?)?;
            resolve_reading(base, reading, a - start, b - start)?
        };
        if let Some(reading) = reading.filter(|reading| !reading.is_empty()) {
            spans.push((a - first, b - first, reading));
        }
    }
    sliced.ruby = None;
    sliced.ruby_source = None;
    if let [(0, end, reading)] = spans.as_slice() {
        if *end == last - first {
            sliced.ruby = Some(reading.clone());
            sliced.ruby_source = Some("manual".into());
        }
    }
    sliced.ruby_spans = spans;
    Some(sliced)
}

/// Split a line at a visible character. The caller supplies linguistic pieces
/// for readings that cross the cut, using its existing reading provider.
pub fn split_line(
    line: &LyricLine,
    position: usize,
    fallback_end: Option<f64>,
    mut resolve_reading: impl FnMut(&str, &str, usize, usize) -> Option<Option<String>>,
) -> Option<(LyricLine, LyricLine)> {
    let byte = line.text.char_indices().nth(position)?.0;
    let (left_text, right_text) = line.text.split_at(byte);
    if left_text.chars().all(whitespace) || right_text.chars().all(whitespace) {
        return None;
    }
    let fallback;
    let original = if line.segments.is_empty() {
        fallback = [LyricSegment::new(line.start, line.text.clone())];
        &fallback[..]
    } else {
        &line.segments
    };
    if !original
        .iter()
        .flat_map(|segment| segment.text.bytes())
        .eq(line.text.bytes())
    {
        return None;
    }
    let (mut left_segments, mut right_segments) = (Vec::new(), Vec::new());
    let mut cursor = 0;
    let mut split_time = None;
    for (index, segment) in original.iter().enumerate() {
        let length = segment.text.chars().count();
        let end = cursor + length;
        if end <= position {
            left_segments.push(segment.clone());
        } else if cursor >= position {
            right_segments.push(segment.clone());
        } else {
            let cut = position - cursor;
            let end_time = if line.segments.is_empty() {
                line.end.or(fallback_end)
            } else {
                segment_end(line, index, fallback_end)
            };
            let boundary = end_time
                .filter(|&end| end > segment.start)
                .unwrap_or_else(|| (segment.start + 1.0).max(line.start + 1.0));
            let split = if segment.instant {
                segment.start
            } else {
                segment.start + (boundary - segment.start) * cut as f64 / length as f64
            };
            split_time = Some(split);
            let mut left = slice_segment(segment, 0, cut, &mut resolve_reading)?;
            let mut right = slice_segment(segment, cut, length, &mut resolve_reading)?;
            left.end = if line.has_karaoke {
                if segment.instant {
                    segment.end
                } else {
                    Some(split)
                }
            } else {
                None
            };
            right.start = split;
            if line.has_karaoke {
                left.needs_timing_review = true;
                right.needs_timing_review = true;
            }
            left_segments.push(left);
            right_segments.push(right);
        }
        cursor = end;
    }
    let split_time = split_time.or_else(|| right_segments.first().map(|segment| segment.start))?;
    if split_time < line.start {
        return None;
    }
    let left_end = if line.has_karaoke || line.end.is_some() {
        left_segments.last()?.end.or(Some(split_time))
    } else {
        None
    };
    let visual_row = newline_count(left_text);
    let mut left = LyricLine {
        start: line.start,
        end: left_end,
        end_inferred: line.end_inferred,
        text: left_text.into(),
        segments: left_segments,
        has_karaoke: line.has_karaoke,
        is_blockquote: line.is_blockquote,
        style_spans: line
            .style_spans
            .iter()
            .filter(|span| span.start < position)
            .map(|span| StyleSpan {
                end: span.end.min(position),
                ..*span
            })
            .collect(),
        reading_groups: line
            .reading_groups
            .iter()
            .copied()
            .filter(|&(_, end)| end <= position)
            .collect(),
        translation_lines: line
            .translation_lines
            .iter()
            .copied()
            .filter(|&row| row < visual_row || (row == visual_row && !left_text.ends_with('\n')))
            .collect(),
    };
    let mut right = LyricLine {
        start: split_time,
        end: line.end,
        end_inferred: line.end_inferred,
        text: right_text.into(),
        segments: right_segments,
        has_karaoke: line.has_karaoke,
        is_blockquote: line.is_blockquote,
        style_spans: line
            .style_spans
            .iter()
            .filter(|span| span.end > position)
            .map(|span| StyleSpan {
                start: span.start.saturating_sub(position),
                end: span.end - position,
                flags: span.flags,
            })
            .collect(),
        reading_groups: line
            .reading_groups
            .iter()
            .filter(|&&(start, end)| start >= position && end >= position)
            .map(|&(start, end)| (start - position, end - position))
            .collect(),
        translation_lines: line
            .translation_lines
            .iter()
            .filter_map(|&row| row.checked_sub(visual_row))
            .collect(),
    };
    if right.translation_lines.contains(&0) {
        right.text.insert(0, '\n');
        right
            .segments
            .insert(0, LyricSegment::new(right.start, "\n".into()));
        for span in &mut right.style_spans {
            span.start += 1;
            span.end += 1;
        }
        for (a, b) in &mut right.reading_groups {
            *a += 1;
            *b += 1;
        }
        for row in &mut right.translation_lines {
            *row += 1;
        }
    }
    assign_visual_rows(&mut left.segments);
    assign_visual_rows(&mut right.segments);
    Some((left, right))
}

/// Join adjacent lines without changing the absolute timing of their chunks.
pub fn merge_lines(lines: Vec<LyricLine>, separator: &str) -> Option<LyricLine> {
    if lines.len() < 2
        || lines.windows(2).any(|pair| pair[1].start < pair[0].start)
        || (separator != "\n" && lines.iter().any(|line| !line.translation_lines.is_empty()))
    {
        return None;
    }
    let first = lines.first()?;
    let mut merged = LyricLine {
        start: first.start,
        end: lines.last()?.end,
        is_blockquote: first.is_blockquote,
        has_karaoke: lines
            .iter()
            .any(|line| line.has_karaoke || line.start != first.start),
        ..LyricLine::default()
    };
    let mut chars = 0;
    let mut rows = 0;
    let mut lines = lines.into_iter().enumerate().peekable();
    while let Some((index, mut line)) = lines.next() {
        if index != 0 && !separator.is_empty() {
            merged
                .segments
                .push(LyricSegment::new(line.start, separator.into()));
            merged.text.push_str(separator);
            chars += separator.chars().count();
            rows += newline_count(separator);
        }
        if line.segments.is_empty() {
            line.segments
                .push(LyricSegment::new(line.start, line.text.clone()));
        }
        if !line
            .segments
            .iter()
            .flat_map(|segment| segment.text.bytes())
            .eq(line.text.bytes())
        {
            return None;
        }
        if let Some((_, next)) = lines.peek() {
            line.segments
                .last_mut()?
                .end
                .get_or_insert(line.end.unwrap_or(next.start));
        }
        merged.segments.extend(line.segments);
        merged
            .style_spans
            .extend(line.style_spans.into_iter().map(|span| StyleSpan {
                start: span.start + chars,
                end: span.end + chars,
                flags: span.flags,
            }));
        merged.reading_groups.extend(
            line.reading_groups
                .into_iter()
                .map(|(a, b)| (a + chars, b + chars)),
        );
        merged
            .translation_lines
            .extend(line.translation_lines.into_iter().map(|row| row + rows));
        merged.text.push_str(&line.text);
        chars += line.text.chars().count();
        rows += newline_count(&line.text);
    }
    assign_visual_rows(&mut merged.segments);
    Some(merged)
}

/// Shift an inclusive range of lines and word boundaries, with no partial result.
pub fn shift_timing(
    mut lines: Vec<LyricLine>,
    delta_ms: f64,
    first: usize,
    last: usize,
) -> Option<Vec<LyricLine>> {
    if first > last || !delta_ms.is_finite() {
        return None;
    }
    let delta = delta_ms / 1000.0;
    let shift = |value: &mut f64| {
        let shifted = *value + delta;
        let rounded: f64 = format!("{shifted:.9}").parse().ok()?;
        if !rounded.is_finite() || rounded < 0.0 {
            return None;
        }
        *value = rounded;
        Some(())
    };
    for line in lines.get_mut(first..=last)? {
        shift(&mut line.start)?;
        if let Some(end) = &mut line.end {
            shift(end)?;
        }
        for segment in &mut line.segments {
            shift(&mut segment.start)?;
            if let Some(end) = &mut segment.end {
                shift(end)?;
            }
        }
    }
    Some(lines)
}
