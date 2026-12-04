use std::ops::Range;
use std::sync::Arc;

use eframe::egui::epaint::text::FontsView;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, pos2, vec2, Color32, FontFamily, FontId, Galley, Id, Painter, Pos2, Rect, Sense, Shape,
    Stroke, StrokeKind, Ui,
};
use unicode_linebreak::{linebreaks, BreakOpportunity};
use unicode_segmentation::UnicodeSegmentation;

use crate::player_lyrics::{Group, Lyrics, Reading, Row};

pub const BOLD_FAMILY: &str = "Lyric emphasis";

pub struct Display<'a> {
    pub lyrics: Option<&'a Lyrics>,
    pub position: u64,
    pub offset_ms: f64,
    pub seekable: bool,
    pub translations: bool,
    pub readings: bool,
    pub message: &'a str,
}

impl Display<'_> {
    fn seek(&self, start: f64) -> u64 {
        (start * 1000.0 + self.offset_ms).round() as u64
    }
}

#[derive(Clone, Copy)]
struct Colors {
    base: Color32,
    secondary: Color32,
    highlight: Color32,
}

struct Block<'a> {
    group: Option<&'a Group>,
    rows: Vec<RowLayout<'a>>,
    height: f32,
    offset: i32,
}

struct RowLayout<'a> {
    source: &'a Row,
    lines: Vec<VisualLine<'a>>,
    height: f32,
}

struct VisualLine<'a> {
    chars: Range<usize>,
    base: Arc<Galley>,
    annotations: Vec<Annotation<'a>>,
    width: f32,
    scale: f32,
    reading_height: f32,
}

impl VisualLine<'_> {
    fn height(&self) -> f32 {
        (self.base.size().y + self.reading_height) * self.scale
    }
}

struct Annotation<'a> {
    source: &'a Reading,
    galley: Arc<Galley>,
    left: f32,
}

struct LyricText<'a> {
    row: &'a Row,
    bytes: Vec<usize>,
    size: f32,
    color: Color32,
}

impl LyricText<'_> {
    fn job(&self, range: Range<usize>, padding: &[(usize, f32)], bold: bool) -> LayoutJob {
        let mut cuts = vec![range.start, range.end];
        for span in &self.row.styles {
            cuts.extend(
                [span.start, span.end]
                    .into_iter()
                    .filter(|point| range.contains(point)),
            );
        }
        cuts.extend(
            padding
                .iter()
                .map(|(point, _)| *point)
                .filter(|point| range.contains(point)),
        );
        cuts.sort_unstable();
        cuts.dedup();
        let mut job = LayoutJob::default();
        for pair in cuts.windows(2) {
            let start = pair[0];
            let flags = self
                .row
                .styles
                .iter()
                .filter(|span| span.start <= start && start < span.end)
                .fold(0, |flags, span| flags | span.flags);
            let emphasized = flags & 1 != 0;
            let font = if emphasized && bold {
                FontId::new(self.size + 1.0, FontFamily::Name(BOLD_FAMILY.into()))
            } else {
                FontId::proportional(self.size + if emphasized { 1.5 } else { 0.0 })
            };
            let stroke = Stroke::new(1.0_f32, self.color);
            let spacing = padding
                .iter()
                .filter(|(point, _)| *point == start)
                .map(|(_, space)| *space)
                .sum();
            job.append(
                &self.row.text[self.bytes[start]..self.bytes[pair[1]]],
                spacing,
                TextFormat {
                    font_id: font,
                    color: self.color,
                    italics: flags & 2 != 0,
                    underline: if flags & 8 != 0 { stroke } else { Stroke::NONE },
                    strikethrough: if flags & 4 != 0 { stroke } else { Stroke::NONE },
                    ..Default::default()
                },
            );
        }
        job
    }
}

pub fn show(ui: &mut Ui, display: Display<'_>) -> Option<u64> {
    let available = ui.available_size();
    if available.x <= 0.0 || available.y <= 0.0 {
        return None;
    }
    let colors = Colors {
        base: ui.visuals().text_color(),
        secondary: ui.visuals().weak_text_color(),
        highlight: if ui.visuals().dark_mode {
            Color32::from_rgb(255, 211, 132)
        } else {
            Color32::from_rgb(128, 55, 6)
        },
    };
    let now = (display.position as f64 - display.offset_ms) / 1000.0;
    let active = display
        .lyrics
        .and_then(|lyrics| lyrics.timeline.at(display.position, display.offset_ms));
    let compact = available.y < 235.0;
    let count: i32 = if compact { 1 } else { 2 };
    let mut blocks = Vec::new();
    for offset in -count..=count {
        let index = if let Some(active) = active {
            active.checked_add_signed(offset as isize)
        } else if offset > 0 {
            Some((offset - 1) as usize)
        } else {
            None
        };
        let group = index.and_then(|index| display.lyrics?.lines.get(index));
        if offset != 0 && group.is_none() {
            continue;
        }
        let mut rows = Vec::new();
        if let Some(group) = group {
            for row in group.visible(display.translations) {
                let size = match (offset.abs(), compact) {
                    (0, false) => 34.0,
                    (0, true) => 26.0,
                    (1, _) => 20.0,
                    _ => 15.0,
                };
                let size = if row.translation { size * 0.75 } else { size };
                let color = if offset == 0 && !row.translation && row.cues.is_empty() {
                    colors.base
                } else {
                    colors.secondary
                };
                let width = (available.x - if row.quote { 32.0 } else { 18.0 }).max(1.0);
                let show_readings = display.readings && offset == 0;
                rows.push(
                    ui.fonts_mut(|fonts| layout_row(fonts, row, size, width, color, show_readings)),
                );
            }
        }
        let full_height = (rows.iter().map(|row| row.height + 4.0).sum::<f32>() + 12.0).max(35.0);
        let height = match offset.abs() {
            0 => full_height,
            1 => full_height.min((available.y * 0.20).max(34.0)),
            _ => full_height.min((available.y * 0.13).max(28.0)),
        };
        blocks.push(Block {
            group,
            rows,
            height,
            offset,
        });
    }

    let foreground_height = blocks
        .iter()
        .find(|block| block.offset == 0)
        .unwrap()
        .height;
    let scrollable = foreground_height >= available.y;
    if scrollable {
        blocks.retain(|block| block.offset >= 0);
    }
    let before: f32 = blocks
        .iter()
        .take_while(|block| block.offset < 0)
        .map(|block| block.height)
        .sum();
    let top = if scrollable {
        0.0
    } else {
        (available.y * 0.49 - before - foreground_height * 0.5).max(0.0)
    };
    let mut seek = None;
    let scroll_id = Id::new("lyric stage");
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .auto_shrink([false, false]);
    if scrollable {
        scroll = scroll.id_salt((scroll_id, active));
    }
    scroll.show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(top);
        for block in blocks {
            let sense = if display.seekable && block.group.is_some() {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), block.height), sense);
            if let Some(group) = block.group {
                response.widget_info(|| {
                    let label = block
                        .rows
                        .iter()
                        .map(|row| row.source.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, display.seekable, label)
                });
                if response.clicked() {
                    seek = Some(display.seek(group.start));
                }
                let painter = ui.painter().with_clip_rect(rect);
                let mut y = rect.top() + 6.0;
                if response.hovered() && display.seekable {
                    painter.rect_filled(rect.shrink(1.0), 7.0, colors.base.gamma_multiply(0.065));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if response.has_focus() {
                    painter.rect_stroke(
                        rect.shrink(1.0),
                        7.0,
                        ui.visuals().selection.stroke,
                        StrokeKind::Inside,
                    );
                }
                paint_quotes(&painter, &block.rows, rect, y, colors.highlight);
                for row in block.rows {
                    paint_row(
                        &painter,
                        &row,
                        rect,
                        y,
                        now,
                        block.offset == 0,
                        colors.highlight,
                    );
                    y += row.height + 4.0;
                }
            } else {
                let text = ui.painter().layout(
                    display.message.to_owned(),
                    FontId::proportional(16.0),
                    colors.secondary,
                    rect.width(),
                );
                ui.painter()
                    .galley(rect.center() - text.size() * 0.5, text, colors.secondary);
            }
        }
        ui.add_space(8.0);
    });
    seek
}

fn layout_row<'a>(
    fonts: &mut FontsView<'_>,
    row: &'a Row,
    size: f32,
    width: f32,
    color: Color32,
    show_readings: bool,
) -> RowLayout<'a> {
    let bytes: Vec<_> = row
        .text
        .char_indices()
        .map(|(byte, _)| byte)
        .chain([row.text.len()])
        .collect();
    let len = bytes.len() - 1;
    if len == 0 {
        return RowLayout {
            source: row,
            lines: Vec::new(),
            height: size * 0.44,
        };
    }
    let text = LyricText {
        row,
        bytes,
        size,
        color,
    };
    let bold = fonts
        .definitions()
        .families
        .contains_key(&FontFamily::Name(BOLD_FAMILY.into()));
    let plain = fonts.layout_job(text.job(0..len, &[], bold));
    let mut boxes = Vec::new();
    let mut padding = vec![0.0; len + 1];
    if show_readings {
        for ruby in &row.readings {
            let galley = fonts.layout_no_wrap(
                ruby.text.clone(),
                FontId::proportional((size * 0.47).max(10.5)),
                color,
            );
            let plain_width = x_at(&plain, ruby.base.end) - x_at(&plain, ruby.base.start);
            let extra = (galley.size().x - plain_width).max(0.0);
            padding[ruby.base.end] += extra;
            boxes.push((ruby, galley, extra * 0.5));
        }
    }
    for index in 1..padding.len() {
        padding[index] += padding[index - 1];
    }
    let measure = |start: usize, end: usize| {
        x_at(&plain, end) - x_at(&plain, start) + padding[end] - padding[start]
    };
    let ranges = wrap(&text, width, measure, show_readings);
    let mut lines = Vec::with_capacity(ranges.len());
    let mut height = 0.0;
    let mut first_reading = 0;
    for chars in ranges {
        let matching =
            boxes[first_reading..].partition_point(|(ruby, _, _)| ruby.base.start < chars.end);
        let reading_boxes = &boxes[first_reading..first_reading + matching];
        first_reading += matching;
        let mut spaces = Vec::new();
        for (ruby, _, half) in reading_boxes {
            if *half > 0.0 {
                spaces.extend([(ruby.base.start, *half), (ruby.base.end, *half)]);
            }
        }
        let base = if chars == (0..len) && spaces.is_empty() {
            plain.clone()
        } else {
            fonts.layout_job(text.job(chars.clone(), &spaces, bold))
        };
        let trailing: f32 = spaces
            .iter()
            .filter(|(point, _)| *point == chars.end)
            .map(|(_, width)| *width)
            .sum();
        let mut line_width = base.size().x + trailing;
        let mut reading_height: f32 = 0.0;
        let mut annotations = Vec::new();
        for (ruby, galley, _) in reading_boxes {
            let a = ruby.base.start.saturating_sub(chars.start);
            let b = ruby.base.end - chars.start;
            let center = (x_at(&base, a) + end_at(&base, b)) * 0.5;
            let left = (center - galley.size().x * 0.5).max(0.0);
            line_width = line_width.max(left + galley.size().x);
            reading_height = reading_height.max(galley.size().y + 2.0);
            annotations.push(Annotation {
                source: ruby,
                galley: galley.clone(),
                left,
            });
        }
        let line = VisualLine {
            chars,
            base,
            annotations,
            width: line_width,
            scale: (width / line_width.max(1.0)).min(1.0),
            reading_height,
        };
        height += line.height() + 2.0;
        lines.push(line);
    }
    RowLayout {
        source: row,
        lines,
        height,
    }
}

fn wrap(
    text: &LyricText<'_>,
    width: f32,
    measure: impl Fn(usize, usize) -> f32,
    protect_readings: bool,
) -> Vec<Range<usize>> {
    let len = text.bytes.len() - 1;
    if measure(0, len) <= width
        && !text
            .row
            .text
            .contains(['\r', '\x0b', '\x0c', '\u{85}', '\u{2028}', '\u{2029}'])
    {
        return vec![0..len];
    }
    let safe = |point: usize| {
        if !protect_readings {
            return true;
        }
        let next = text
            .row
            .readings
            .partition_point(|ruby| ruby.base.start < point);
        next == 0 || text.row.readings[next - 1].base.end <= point
    };
    let nearby = |byte| {
        text.bytes
            .binary_search(&byte)
            .ok()
            .filter(|&point| safe(point))
    };
    let breaks: Vec<_> = linebreaks(&text.row.text)
        .filter_map(|(byte, kind)| {
            nearby(byte).map(|point| (point, kind == BreakOpportunity::Mandatory))
        })
        .collect();
    let mut emergency = None;
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < len {
        let mut end = None;
        let after = breaks.partition_point(|(point, _)| *point <= start);
        for &(point, mandatory) in &breaks[after..] {
            if measure(start, point) > width {
                break;
            }
            end = Some(point);
            if mandatory {
                break;
            }
        }
        let end = end.unwrap_or_else(|| {
            let emergency: &Vec<_> = emergency.get_or_insert_with(|| {
                text.row
                    .text
                    .grapheme_indices(true)
                    .filter_map(|(byte, _)| nearby(byte))
                    .chain([len])
                    .collect()
            });
            let after = emergency.partition_point(|point| *point <= start);
            let upper = breaks
                .get(breaks.partition_point(|(point, _)| *point <= start))
                .map_or(len, |&(point, _)| point);
            emergency[after..]
                .iter()
                .copied()
                .take_while(|&point| point <= upper && measure(start, point) <= width)
                .last()
                .unwrap_or(emergency[after])
        });
        ranges.push(start..end);
        start = end;
    }
    ranges
}

fn x_at(galley: &Galley, index: usize) -> f32 {
    galley.rows.first().map_or(0.0, |row| row.x_offset(index))
}

fn end_at(galley: &Galley, index: usize) -> f32 {
    galley
        .rows
        .first()
        .and_then(|row| row.glyphs.get(index.checked_sub(1)?))
        .map_or(0.0, |glyph| glyph.max_x())
}

fn paint_row(
    painter: &Painter,
    row: &RowLayout<'_>,
    bounds: Rect,
    mut y: f32,
    time: f64,
    active: bool,
    highlight: Color32,
) {
    let mut sweeps = vec![vec![]; row.lines.len()];
    if active {
        for cue in &row.source.cues {
            let fragments = row.lines.iter().enumerate().filter_map(|(i, line)| {
                let first = cue.chars.start.max(line.chars.start) - line.chars.start;
                let end = cue
                    .chars
                    .end
                    .min(line.chars.end)
                    .saturating_sub(line.chars.start);
                (first < end).then(|| {
                    (
                        i,
                        x_at(&line.base, first) * line.scale,
                        end_at(&line.base, end) * line.scale,
                    )
                })
            });
            reveal(cue.revealed(time), fragments, &mut sweeps);
        }
    }
    for (line, sweep) in row.lines.iter().zip(sweeps) {
        let x = bounds.center().x - line.width * line.scale * 0.5;
        let origin = pos2(x, y + line.reading_height * line.scale);
        draw_galley(painter, &line.base, origin, line.scale, &sweep, highlight);
        for ruby in &line.annotations {
            let mut clips = [Vec::new()];
            if active {
                for cue in &ruby.source.cues {
                    let first = x_at(&ruby.galley, cue.chars.start) * line.scale;
                    let end = end_at(&ruby.galley, cue.chars.end) * line.scale;
                    reveal(
                        cue.revealed(time),
                        [(0, first, end)].into_iter(),
                        &mut clips,
                    );
                }
            }
            let y = origin.y - (ruby.galley.size().y + 2.0) * line.scale;
            draw_galley(
                painter,
                &ruby.galley,
                pos2(x + ruby.left * line.scale, y),
                line.scale,
                &clips[0],
                highlight,
            );
        }
        y += line.height() + 2.0;
    }
}

fn paint_quotes(
    painter: &Painter,
    rows: &[RowLayout<'_>],
    bounds: Rect,
    mut y: f32,
    color: Color32,
) {
    for run in rows.chunk_by(|a, b| a.source.quote == b.source.quote) {
        let height: f32 = run.iter().map(|row| row.height + 4.0).sum();
        if run[0].source.quote && height > 8.0 {
            let width = run
                .iter()
                .flat_map(|row| &row.lines)
                .map(|line| line.width * line.scale)
                .fold(0.0, f32::max);
            let x = bounds.center().x - width * 0.5 - 12.0;
            painter.line_segment(
                [pos2(x, y + 2.0), pos2(x, y + height - 5.0)],
                Stroke::new(2.0_f32, color.gamma_multiply(0.65)),
            );
        }
        y += height;
    }
}

fn reveal(
    progress: Range<f32>,
    fragments: impl Iterator<Item = (usize, f32, f32)>,
    sweeps: &mut [Vec<(f32, f32)>],
) {
    if progress.is_empty() {
        return;
    }
    let fragments: Vec<_> = fragments.filter(|(_, first, end)| end > first).collect();
    let total: f32 = fragments.iter().map(|(_, first, end)| end - first).sum();
    let start = total * progress.start;
    let stop = total * progress.end;
    let mut consumed = 0.0;
    for (line, first, end) in fragments {
        let length = end - first;
        let interval_start = consumed;
        consumed += length;
        let from = (start - interval_start).max(0.0);
        let to = (stop - interval_start).min(length);
        if from >= to {
            continue;
        }
        let first = first + from;
        let next = first + to - from;
        let intervals = &mut sweeps[line];
        if let Some(previous) = intervals.last_mut().filter(|previous| first <= previous.1) {
            previous.1 = previous.1.max(next);
        } else {
            intervals.push((first, next));
        }
    }
}

fn draw_galley(
    painter: &Painter,
    galley: &Arc<Galley>,
    origin: Pos2,
    scale: f32,
    highlight_spans: &[(f32, f32)],
    highlight: Color32,
) {
    let mut text = egui::epaint::TextShape::new(origin, galley.clone(), highlight);
    if scale < 1.0 {
        let translate = egui::emath::TSTransform::new(origin.to_vec2() * (1.0 - scale), scale);
        text.transform(translate);
    }
    painter.add(Shape::Text(text.clone()));
    for &(first, end) in highlight_spans {
        let rect = Rect::from_min_max(
            pos2(origin.x + first, origin.y),
            pos2(origin.x + end, origin.y + galley.size().y * scale),
        );
        let mut colored = text.clone();
        colored.override_text_color = Some(highlight);
        painter.with_clip_rect(rect).add(Shape::Text(colored));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyric_source::TimedSource;
    use lrcplus_lyric_formats_v1::LyricDocument;

    #[test]
    fn wide_readings_stay_centered_over_their_bases_when_wrapping() {
        let text = "[format:lrcx]\n[00:00.000]First {日|ひらがなひらがな}{本|ほん} after";
        let lyrics = Lyrics::from_source(TimedSource {
            text: text.into(),
            document: LyricDocument::parse_lrcx(text, false).unwrap(),
        });
        let row = lyrics.lines[0].visible(true).next().unwrap();
        let context = egui::Context::default();
        crate::player::install_fonts(&context);
        let _ = context.run(egui::RawInput::default(), |ctx| {
            ctx.fonts_mut(|fonts| {
                assert!(fonts.has_glyphs(&FontId::proportional(30.0), "日本ひらがな"));
                let wrapped = layout_row(fonts, row, 30.0, 116.0, Color32::BLACK, true);
                assert!(wrapped.lines.len() > 1);
                let mut count = 0;
                for line in &wrapped.lines {
                    assert!(line.width * line.scale <= 116.01);
                    for ruby in &line.annotations {
                        let base = &ruby.source.base;
                        assert!(line.chars.start <= base.start && base.end <= line.chars.end);
                        let center = (x_at(&line.base, base.start - line.chars.start)
                            + end_at(&line.base, base.end - line.chars.start))
                            * 0.5;
                        let ruby_center = ruby.left + ruby.galley.size().x * 0.5;
                        assert!(
                            (center - ruby_center).abs() < 1.2,
                            "{center} vs {ruby_center}"
                        );
                        count += 1;
                    }
                }
                assert_eq!(count, 2);
                let hidden = layout_row(fonts, row, 30.0, 116.0, Color32::BLACK, false);
                assert!(hidden
                    .lines
                    .iter()
                    .all(|line| line.annotations.is_empty() && line.reading_height == 0.0));
            });
        });
    }

    #[test]
    fn fallback_wrap_keeps_combining_characters_and_annotations_intact() {
        let row = Row {
            text: "e\u{301}{body}".into(),
            translation: false,
            quote: false,
            styles: Vec::new(),
            readings: vec![Reading {
                base: 2..8,
                text: "reading".into(),
                cues: Vec::new(),
            }],
            cues: Vec::new(),
        };
        let bytes = row
            .text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain([row.text.len()])
            .collect();
        let text = LyricText {
            row: &row,
            bytes,
            size: 20.0,
            color: Color32::BLACK,
        };
        assert_eq!(
            wrap(&text, 1.0, |from, to| (to - from) as f32, true),
            [0..2, 2..8]
        );
    }

    #[test]
    fn a_timed_word_reveals_its_wrapped_fragments_in_order() {
        let spans = [(0, 9.0, 27.0), (1, 5.0, 17.0)];
        let mut sweeps = [Vec::new(), Vec::new()];
        reveal(0.0..0.5, spans.into_iter(), &mut sweeps);
        assert_eq!(sweeps[0], [(9.0, 24.0)]);
        assert!(sweeps[1].is_empty());
        reveal(0.5..0.8, spans.into_iter(), &mut sweeps);
        assert_eq!(sweeps[0], [(9.0, 27.0)]);
        assert_eq!(sweeps[1], [(5.0, 11.0)]);
    }
}
