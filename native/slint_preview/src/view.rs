use std::ops::Range;
use std::rc::Rc;

use slint::{Model, ModelRc, VecModel};

use crate::player_lyrics::{Cue, Lyrics, Row};
use crate::{LyricCell, LyricRow, Preview};

pub struct LyricView {
    lyrics: Lyrics,
    groups: Vec<Range<usize>>,
    rows: Vec<DisplayRow>,
}

struct DisplayRow {
    cells: Rc<VecModel<LyricCell>>,
    pieces: Vec<Piece>,
}

struct Piece {
    base: Range<usize>,
    reading: Option<usize>,
}

impl DisplayRow {
    fn new(row: &Row) -> Self {
        let chars: Vec<_> = row.text.chars().collect();
        let mut boundaries = vec![0, chars.len()];
        let mut offsets = row.text.char_indices().map(|(offset, _)| offset).peekable();
        let mut char_index = 0;
        for (offset, _) in unicode_linebreak::linebreaks(&row.text) {
            while offsets.next_if(|&index| index < offset).is_some() {
                char_index += 1;
            }
            boundaries.push(char_index);
        }
        for cue in &row.cues {
            boundaries.extend([cue.chars.start, cue.chars.end]);
        }
        for reading in &row.readings {
            boundaries.extend([reading.base.start, reading.base.end]);
        }
        for span in &row.styles {
            boundaries.extend([span.start, span.end]);
        }
        boundaries.retain(|&at| {
            at <= chars.len()
                && !row
                    .readings
                    .iter()
                    .any(|reading| at > reading.base.start && at < reading.base.end)
        });
        boundaries.sort_unstable();
        boundaries.dedup();

        let mut cells = Vec::new();
        let mut pieces = Vec::new();
        for pair in boundaries.windows(2) {
            let base = pair[0]..pair[1];
            let reading = row.readings.iter().position(|reading| reading.base == base);
            let flags = row
                .styles
                .iter()
                .filter(|span| span.start < base.end && base.start < span.end)
                .fold(0, |flags, span| flags | span.flags);
            cells.push(LyricCell {
                base: chars[base.clone()].iter().collect::<String>().into(),
                reading: reading
                    .map_or("", |index| row.readings[index].text.as_str())
                    .into(),
                bold: flags & 1 != 0,
                italic: flags & 2 != 0,
                strike: flags & 4 != 0,
                underline: flags & 8 != 0,
                ..Default::default()
            });
            pieces.push(Piece { base, reading });
        }
        Self {
            cells: Rc::new(VecModel::from(cells)),
            pieces,
        }
    }

    fn update(&self, row: &Row, now: f64) {
        for (index, piece) in self.pieces.iter().enumerate() {
            let base_fill = fill(&row.cues, &piece.base, now);
            let ruby_fill = piece.reading.map_or(0.0, |index| {
                let reading = &row.readings[index];
                fill(&reading.cues, &(0..reading.text.chars().count()), now)
            });
            let mut cell = self.cells.row_data(index).unwrap();
            if (cell.base_fill, cell.ruby_fill) != (base_fill, ruby_fill) {
                cell.base_fill = base_fill;
                cell.ruby_fill = ruby_fill;
                self.cells.set_row_data(index, cell);
            }
        }
    }
}

fn fill(cues: &[Cue], target: &Range<usize>, now: f64) -> f32 {
    let mut covered = false;
    let mut revealed = 0.0;
    for cue in cues {
        let first = cue.chars.start.max(target.start);
        let last = cue.chars.end.min(target.end);
        if first >= last {
            continue;
        }
        covered = true;
        let sweep = cue.revealed(now);
        let origin = cue.chars.start as f32;
        let width = cue.chars.len() as f32;
        let start = (origin + width * sweep.start).max(first as f32);
        let end = (origin + width * sweep.end).min(last as f32);
        revealed += (end - start).max(0.0);
    }
    if covered {
        (revealed / target.len() as f32).min(1.0)
    } else {
        1.0
    }
}

impl LyricView {
    pub fn new(lyrics: Lyrics, ui: &Preview) -> Self {
        let mut groups = Vec::new();
        let mut rows = Vec::new();
        let mut model = Vec::new();
        for (index, group) in lyrics.lines.iter().enumerate() {
            let first = rows.len();
            for row in group.visible(true) {
                let display = DisplayRow::new(row);
                model.push(LyricRow {
                    group: index as i32,
                    seek_seconds: ((group.start + lyrics.offset / 1000.0).max(0.0)) as f32,
                    translation: row.translation,
                    quote: row.quote,
                    cells: ModelRc::from(display.cells.clone()),
                });
                rows.push(display);
            }
            groups.push(first..rows.len());
        }
        ui.set_rows(ModelRc::new(VecModel::from(model)));
        Self {
            lyrics,
            groups,
            rows,
        }
    }

    pub fn update(&self, position: u64, ui: &Preview) {
        let group = self.lyrics.timeline.at(position, self.lyrics.offset);
        let index = group.map_or(-1, |index| index as i32);
        if let Some(group) = group {
            let now = (position as f64 - self.lyrics.offset) / 1000.0;
            for (display, row) in self.rows[self.groups[group].clone()]
                .iter()
                .zip(self.lyrics.lines[group].visible(true))
            {
                display.update(row, now);
            }
        }
        if ui.get_active_group() != index {
            ui.set_active_group(index);
            ui.set_active_row(group.map_or(0, |index| self.groups[index].start as i32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyric_source::TimedSource;
    use lrcplus_lyric_formats_v1::LyricDocument;

    #[test]
    fn authored_pause_holds_both_karaoke_overlays() {
        let text =
            "[format:LRCX]\n[00:12.000]{穴|<00:12.100>あ<00:12.350><00:12.650>な}<00:12.900>";
        let lyrics = Lyrics::from_source(TimedSource {
            text: text.into(),
            document: LyricDocument::parse_lrcx(text, false).unwrap(),
        });
        let row = lyrics.lines[0].visible(true).next().unwrap();
        let display = DisplayRow::new(row);
        display.update(row, 12.5);
        let held = display.cells.row_data(0).unwrap();
        assert_eq!(held.base_fill, 0.5);
        assert_eq!(held.ruby_fill, 0.5);

        display.update(row, 12.9);
        let complete = display.cells.row_data(0).unwrap();
        assert_eq!(complete.base_fill, 1.0);
        assert_eq!(complete.ruby_fill, 1.0);
    }

    #[test]
    fn wrap_opportunities_keep_ruby_together_and_preserve_emphasis() {
        let text =
            "[format:LRCX]\n[00:00.000]**lead** <00:02.000>{東京|とうきょう} and <u>underlined</u>";
        let lyrics = Lyrics::from_source(TimedSource {
            text: text.into(),
            document: LyricDocument::parse_lrcx(text, false).unwrap(),
        });
        let row = lyrics.lines[0].visible(true).next().unwrap();
        let display = DisplayRow::new(row);
        let cells: Vec<_> = display.cells.iter().collect();
        assert!(cells.iter().any(|cell| cell.base == "lead" && cell.bold));
        assert!(cells
            .iter()
            .any(|cell| cell.base == "東京" && cell.reading == "とうきょう"));
        assert!(cells
            .iter()
            .any(|cell| cell.base == "underlined" && cell.underline));
    }
}
