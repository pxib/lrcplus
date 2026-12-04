#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StyleSpan {
    pub start: usize,
    pub end: usize,
    pub flags: u8,
}

pub(crate) fn whitespace(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

fn escapable(ch: char) -> bool {
    matches!(ch, '*' | '~' | '<' | '>' | '\\')
}

/// Parse inline formatting in character coordinates. Cuts prevent a marker
/// from spanning multiple timed chunks while allowing styles to cross cuts.
pub fn parse_emphasis(source: &str, cuts: &[usize]) -> (String, Vec<StyleSpan>, Vec<usize>) {
    let chars: Vec<_> = source.chars().collect();
    let size = chars.len();
    let mut removed = vec![false; size];
    let mut escaped = vec![false; size];
    let mut cursor = 0;
    while cursor + 1 < size {
        if chars[cursor] == '\\' && escapable(chars[cursor + 1]) {
            removed[cursor] = true;
            escaped[cursor + 1] = true;
            cursor += 2;
        } else {
            cursor += 1;
        }
    }

    let mut cuts = cuts.to_vec();
    cuts.extend([0, size]);
    cuts.sort_unstable();
    cuts.dedup();
    let mut stars: Vec<(usize, usize)> = Vec::new();
    let mut strike = Vec::new();
    let mut underline = Vec::new();
    let mut changes = vec![[0i32; 4]; size + 1];
    let can_open = |end: usize| end < size && !whitespace(chars[end]);
    let can_close = |start: usize| start > 0 && !whitespace(chars[start - 1]);
    for cut in cuts.windows(2) {
        let (mut cursor, limit) = (cut[0].min(size), cut[1].min(size));
        while cursor < limit {
            let token = &chars[cursor..limit];
            if token.starts_with(&['<', 'u', '>']) {
                if !escaped[cursor] {
                    underline.push(cursor);
                }
                cursor += 3;
            } else if token.starts_with(&['<', '/', 'u', '>']) {
                if !escaped[cursor] {
                    if let Some(start) = underline.pop() {
                        removed[start..start + 3].fill(true);
                        removed[cursor..cursor + 4].fill(true);
                        changes[start + 3][3] += 1;
                        changes[cursor][3] -= 1;
                    }
                }
                cursor += 4;
            } else if token.starts_with(&['~', '~']) {
                let end = cursor + 2;
                if !escaped[cursor] && !escaped[cursor + 1] {
                    if let Some(start) = can_close(cursor).then(|| strike.pop()).flatten() {
                        removed[start..start + 2].fill(true);
                        removed[cursor..end].fill(true);
                        changes[start + 2][2] += 1;
                        changes[cursor][2] -= 1;
                    } else if can_open(end) {
                        strike.push(cursor);
                    }
                }
                cursor = end;
            } else if chars[cursor] == '*' {
                let end = cursor + token.iter().take_while(|&&ch| ch == '*').count();
                let mut positions = (cursor..end).filter(|&index| !escaped[index]);
                if let Some(first) = positions.next() {
                    let mut count = 1;
                    let mut last = first;
                    for index in positions {
                        last = index;
                        count += 1;
                    }
                    let mut position = first;
                    while count > 0 {
                        let width = if count >= 3 {
                            stars.last().map_or(2, |&(width, _)| width)
                        } else {
                            count
                        };
                        let width = if can_close(first)
                            && stars.last().is_some_and(|&(size, _)| size == width)
                        {
                            let (_, start) = stars.pop().unwrap();
                            let style = usize::from(width == 1);
                            removed[start..start + width].fill(true);
                            removed[position..position + width].fill(true);
                            changes[start + width][style] += 1;
                            changes[position][style] -= 1;
                            width
                        } else if can_open(last + 1) {
                            let width = count.min(2);
                            stars.push((width, position));
                            width
                        } else {
                            break;
                        };
                        position += width;
                        count -= width;
                    }
                }
                cursor = end;
            } else {
                cursor += 1;
            }
        }
    }

    let mut visible = String::with_capacity(source.len());
    let mut spans: Vec<StyleSpan> = Vec::new();
    let mut offsets = Vec::with_capacity(size + 1);
    let mut active = [0; 4];
    let mut position = 0;
    for (index, ch) in chars.into_iter().enumerate() {
        offsets.push(position);
        let mut flags = 0;
        for (style, count) in active.iter_mut().enumerate() {
            *count += changes[index][style];
            if *count > 0 {
                flags |= 1 << style;
            }
        }
        if removed[index] {
            continue;
        }
        visible.push(ch);
        if flags != 0 {
            if let Some(span) = spans
                .last_mut()
                .filter(|span| span.end == position && span.flags == flags)
            {
                span.end += 1;
            } else {
                spans.push(StyleSpan {
                    start: position,
                    end: position + 1,
                    flags,
                });
            }
        }
        position += 1;
    }
    offsets.push(position);
    (visible, spans, offsets)
}

type Markers = (&'static str, &'static str);
const STYLES: [Markers; 4] = [("**", "**"), ("*", "*"), ("~~", "~~"), ("<u>", "</u>")];

fn transition(output: &mut String, before: u8, after: u8, opening: bool) {
    // Styles are nested in flag order. Cancel the common prefix.
    let first_difference = (before ^ after).trailing_zeros() as usize;
    if opening {
        for (index, &(marker, _)) in STYLES.iter().enumerate().skip(first_difference) {
            if after & (1 << index) != 0 {
                output.push_str(marker);
            }
        }
    } else {
        for (index, &(_, marker)) in STYLES.iter().enumerate().skip(first_difference).rev() {
            if before & (1 << index) != 0 {
                output.push_str(marker);
            }
        }
    }
}

/// Serialize one timed segment against style coordinates for the whole line.
pub fn format_emphasis(
    text: &str,
    spans: &[StyleSpan],
    offset: usize,
    ruby: &[(usize, usize, String)],
) -> String {
    let style = |index| {
        spans
            .iter()
            .filter(|span| span.start <= index && index < span.end)
            .fold(0, |flags, span| flags | span.flags)
    };
    let mut previous = offset.checked_sub(1).map_or(0, style);
    let mut current = style(offset);
    let mut markers = ruby.iter().peekable();
    let mut output = String::with_capacity(text.len());
    for (index, ch) in text.chars().enumerate() {
        let next = style(offset + index + 1);
        transition(&mut output, previous, current, true);
        if markers.peek().is_some_and(|marker| marker.0 == index) {
            output.push('{');
        }
        if escapable(ch) {
            output.push('\\');
        }
        output.push(ch);
        if markers.peek().is_some_and(|marker| marker.1 == index) {
            output.push_str(&markers.next().unwrap().2);
        }
        transition(&mut output, current, next, false);
        previous = current;
        current = next;
    }
    output
}
