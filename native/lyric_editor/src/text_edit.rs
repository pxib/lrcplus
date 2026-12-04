use lrcplus_lyric_formats_v1::{LyricLine, LyricSegment, StyleSpan};
use similar::{capture_diff_slices, Algorithm, DiffTag};

pub fn replace_text(line: &mut LyricLine, text: String) {
    if text == line.text {
        return;
    }
    let old: Vec<_> = line.text.chars().collect();
    let new: Vec<_> = text.chars().collect();
    let mut equivalent = vec![None; old.len()];
    let mut origins = Vec::with_capacity(new.len());
    for op in capture_diff_slices(Algorithm::Myers, &old, &new) {
        let from = op.old_range();
        let to = op.new_range();
        match op.tag() {
            DiffTag::Equal => {
                for (old, new) in from.zip(to) {
                    equivalent[old] = Some(new);
                    origins.push(old);
                }
            }
            DiffTag::Insert => {
                origins.extend(std::iter::repeat_n(from.start.saturating_sub(1), to.len()));
            }
            DiffTag::Replace => {
                let length = to.len();
                origins.extend(
                    (0..length).map(|position| from.start + position * from.len() / length),
                );
            }
            DiffTag::Delete => {}
        }
    }

    line.style_spans = remap_styles(&line.style_spans, &origins);
    line.reading_groups = line
        .reading_groups
        .iter()
        .filter_map(|&(a, b)| remap_range(&equivalent, a, b))
        .filter(|&(a, b)| !new[a..b].iter().any(|ch| ch.is_whitespace()))
        .collect();
    line.translation_lines = remap_translations(&line.translation_lines, &old, &new, &equivalent);

    // Reassign edited characters to the existing timed chunks. Only readings
    // with a contiguous unchanged base survive the edit.
    let mut segments = Vec::new();
    let (mut old_start, mut new_start, mut row) = (0, 0, 0);
    for segment in &line.segments {
        let old_end = old_start + segment.text.chars().count();
        let count = origins[new_start..].partition_point(|&index| index < old_end);
        if count != 0 {
            let new_end = new_start + count;
            segments.push(edited_segment(
                segment,
                old_start,
                new_start,
                &new[new_start..new_end],
                &equivalent,
                row,
                line.has_karaoke,
            ));
            row += new[new_start..new_end]
                .iter()
                .filter(|&&ch| ch == '\n')
                .count();
            new_start = new_end;
        }
        old_start = old_end;
    }
    if !new.is_empty() && new_start != new.len() {
        segments = vec![LyricSegment {
            needs_timing_review: line.has_karaoke,
            ..LyricSegment::new(line.start, text.clone())
        }];
    }
    line.text = text;
    line.segments = segments;
    normalize_emphasis(line);
    if line.text.is_empty() {
        line.has_karaoke = false;
    }
}

pub fn normalize_emphasis(line: &mut LyricLine) {
    if line.style_spans.is_empty() {
        return;
    }
    let chars: Vec<_> = line.text.chars().collect();
    let mut flags = vec![0; chars.len()];
    for span in &line.style_spans {
        for value in &mut flags[span.start..span.end] {
            *value |= span.flags;
        }
    }
    let whitespace = |ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch);
    // Star and strike markers need a non-whitespace character on the inside.
    for style in [1, 2, 4] {
        let mut start = 0;
        while start < flags.len() {
            start += flags[start..]
                .iter()
                .take_while(|&&value| value & style == 0)
                .count();
            let end = start
                + flags[start..]
                    .iter()
                    .take_while(|&&value| value & style != 0)
                    .count();
            let leading = chars[start..end]
                .iter()
                .take_while(|&&ch| whitespace(ch))
                .count();
            let trailing = chars[start + leading..end]
                .iter()
                .rev()
                .take_while(|&&ch| whitespace(ch))
                .count();
            for value in &mut flags[start..start + leading] {
                *value &= !style;
            }
            for value in &mut flags[end - trailing..end] {
                *value &= !style;
            }
            start = end;
        }
    }
    line.style_spans.clear();
    for (start, value) in flags
        .into_iter()
        .enumerate()
        .filter(|&(_, value)| value != 0)
    {
        if let Some(last) = line
            .style_spans
            .last_mut()
            .filter(|span| span.end == start && span.flags == value)
        {
            last.end += 1;
        } else {
            line.style_spans.push(StyleSpan {
                start,
                end: start + 1,
                flags: value,
            });
        }
    }
}

fn remap_range(positions: &[Option<usize>], start: usize, end: usize) -> Option<(usize, usize)> {
    let mapped = positions.get(start..end)?;
    let first = (*mapped.first()?)?;
    mapped
        .iter()
        .enumerate()
        .all(|(index, &position)| position == Some(first + index))
        .then_some((first, first + mapped.len()))
}

fn remap_styles(spans: &[StyleSpan], origins: &[usize]) -> Vec<StyleSpan> {
    let mut result: Vec<StyleSpan> = Vec::new();
    for (index, &old) in origins.iter().enumerate() {
        let flags = spans
            .iter()
            .filter(|span| span.start <= old && old < span.end)
            .fold(0, |flags, span| flags | span.flags);
        if flags != 0 {
            if let Some(last) = result
                .last_mut()
                .filter(|span| span.end == index && span.flags == flags)
            {
                last.end += 1;
            } else {
                result.push(StyleSpan {
                    start: index,
                    end: index + 1,
                    flags,
                });
            }
        }
    }
    result
}

fn remap_translations(
    rows: &[usize],
    old: &[char],
    new: &[char],
    positions: &[Option<usize>],
) -> Vec<usize> {
    if rows.is_empty() {
        return Vec::new();
    }
    let new_breaks: Vec<_> = new
        .iter()
        .enumerate()
        .filter_map(|(index, &ch)| (ch == '\n').then_some(index))
        .collect();
    old.iter()
        .enumerate()
        .filter_map(|(index, &ch)| (ch == '\n').then_some(index))
        .enumerate()
        .filter_map(|(row, index)| {
            if rows.contains(&(row + 1)) {
                Some(new_breaks.binary_search(&positions[index]?).ok()? + 1)
            } else {
                None
            }
        })
        .collect()
}

fn edited_segment(
    segment: &LyricSegment,
    old_start: usize,
    new_start: usize,
    new: &[char],
    equivalent: &[Option<usize>],
    row: usize,
    karaoke: bool,
) -> LyricSegment {
    let mut child = segment.clone();
    child.visual_line = row;
    if !segment.text.chars().eq(new.iter().copied()) {
        child.text = new.iter().collect();
        child.mora_cues.clear();
        child.ruby_spans = segment
            .authored_ruby()
            .into_iter()
            .filter_map(|(a, b, reading)| {
                let (a, b) = remap_range(equivalent, old_start + a, old_start + b)?;
                let a = a.checked_sub(new_start)?;
                let b = b - new_start;
                (b <= new.len()).then(|| (a, b, reading.to_owned()))
            })
            .collect();
        child.ruby = match child.ruby_spans.as_slice() {
            [(0, end, ruby)] if *end == new.len() => Some(ruby.clone()),
            _ => None,
        };
        child.ruby_source = child.ruby.as_ref().map(|_| "manual".into());
        let spoken = |text: &str| {
            text.chars()
                .filter(|ch| ch.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        child.needs_timing_review |= karaoke && spoken(&child.text) != spoken(&segment.text);
    }
    child
}
