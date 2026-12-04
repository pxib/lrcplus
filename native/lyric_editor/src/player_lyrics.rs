use std::ops::Range;
use std::path::Path;

use lrcplus_lyric_formats_v1::{LyricLine, LyricSegment, StyleSpan};

use crate::lyric_source::TimedSource;
use crate::playback::Timeline;

pub struct Lyrics {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub lines: Vec<Group>,
    pub timeline: Timeline,
    pub offset: f64,
}

pub struct Group {
    pub start: f64,
    rows: Vec<Row>,
}

pub struct Row {
    pub text: String,
    pub translation: bool,
    pub quote: bool,
    pub styles: Vec<StyleSpan>,
    pub readings: Vec<Reading>,
    pub cues: Vec<Cue>,
}

pub struct Reading {
    pub base: Range<usize>,
    pub text: String,
    pub cues: Vec<Cue>,
}

pub struct Cue {
    pub chars: Range<usize>,
    start: f64,
    end: f64,
    sweep: Range<f32>,
}

impl Cue {
    fn new(chars: Range<usize>, start: f64, end: f64) -> Self {
        Self {
            chars,
            start,
            end,
            sweep: 0.0..1.0,
        }
    }

    fn progress(&self, now: f64) -> f64 {
        if now < self.start {
            0.0
        } else if now >= self.end {
            1.0
        } else {
            (now - self.start) / (self.end - self.start)
        }
    }

    pub fn revealed(&self, now: f64) -> Range<f32> {
        let start = self.sweep.start;
        start..start + (self.sweep.end - start) * self.progress(now) as f32
    }
}

impl Lyrics {
    pub fn open(path: &Path) -> Result<Self, String> {
        TimedSource::load(path).map(Self::from_source)
    }

    pub(crate) fn from_source(source: TimedSource) -> Self {
        let title = source.tag("ti").map(str::to_owned);
        let artist = source.tag("ar").map(str::to_owned);
        let offset = source.document.metadata.offset_ms;
        let mut lines = source.document.lines;
        lines.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut groups: Vec<Group> = Vec::new();
        let mut start = 0;
        while start < lines.len() {
            let timestamp = lines[start].start;
            let end =
                start + 1 + lines[start + 1..].partition_point(|line| line.start == timestamp);
            let next = lines.get(end).map(|line| line.start);
            let rows = lines[start..end]
                .iter()
                .flat_map(|line| rows(line, next))
                .collect();
            groups.push(Group {
                start: timestamp,
                rows,
            });
            start = end;
        }
        let timeline = Timeline::from_starts(groups.iter().map(|group| group.start));
        Self {
            title,
            artist,
            lines: groups,
            timeline,
            offset,
        }
    }
}

impl Group {
    pub fn visible(&self, translations: bool) -> impl Iterator<Item = &Row> {
        self.rows
            .iter()
            .filter(move |row| translations || !row.translation)
    }
}

fn rows(line: &LyricLine, next: Option<f64>) -> Vec<Row> {
    let mut char_offset = 0;
    let segments: Vec<_> = line
        .segments
        .iter()
        .map(|segment| {
            let start = char_offset;
            char_offset += segment.text.chars().count();
            (start..char_offset, segment)
        })
        .collect();
    char_offset = 0;
    line.text
        .split('\n')
        .enumerate()
        .map(|(index, text)| {
            let first = char_offset;
            let last = first + text.chars().count();
            char_offset = last + 1;
            let translation = line.translation_lines.contains(&index);
            let mut row = Row {
                text: text.replace('\0', "�"),
                translation,
                quote: line.is_blockquote,
                styles: line
                    .style_spans
                    .iter()
                    .filter_map(|span| {
                        let a = span.start.max(first);
                        let b = span.end.min(last);
                        (a < b).then(|| StyleSpan {
                            start: a - first,
                            end: b - first,
                            flags: span.flags,
                        })
                    })
                    .collect(),
                readings: Vec::new(),
                cues: Vec::new(),
            };
            if translation || first == last {
                return row;
            }
            let begin = segments.partition_point(|(range, _)| range.end <= first);
            let end = segments.partition_point(|(range, _)| range.start < last);
            let source = &segments[begin..end];
            for (i, (range, segment)) in source.iter().enumerate() {
                let timing = if segment.instant {
                    segment.start..segment.start
                } else {
                    let end = segment
                        .end
                        .or_else(|| {
                            source[i + 1..]
                                .iter()
                                .find(|(range, _)| range.start < last)
                                .map(|(_, next)| next.start)
                        })
                        .or(line.end)
                        .or(next)
                        .unwrap_or(segment.start + 0.5);
                    segment.start..end.max(segment.start)
                };
                let start = range.start.max(first) - first;
                let stop = range.end.min(last) - first;
                let timed = line.has_karaoke && start < stop;
                let mut mora_sweep = false;
                for (a, b, reading) in segment.authored_ruby() {
                    let base_start = range.start + a;
                    let base_end = range.start + b;
                    if base_start < first || base_start >= last || base_start >= base_end {
                        continue;
                    }
                    let length = reading.chars().count();
                    let cues = if line.has_karaoke {
                        reading_cues(segment, a..b, range.len(), length, timing.clone())
                    } else {
                        Vec::new()
                    };
                    if timed && a == 0 && b == range.len() && has_mora(segment) && !cues.is_empty()
                    {
                        mora_sweep = true;
                        let count = cues.len() as f32;
                        row.cues
                            .extend(cues.iter().enumerate().map(|(index, mora)| Cue {
                                chars: start..stop,
                                start: mora.start,
                                end: mora.end,
                                sweep: index as f32 / count..(index + 1) as f32 / count,
                            }));
                    }
                    row.readings.push(Reading {
                        base: base_start - first..base_end.min(last) - first,
                        text: reading.replace('\0', "�"),
                        cues,
                    });
                }
                if timed && !mora_sweep {
                    row.cues
                        .push(Cue::new(start..stop, timing.start, timing.end));
                }
            }
            row
        })
        .collect()
}

fn has_mora(segment: &LyricSegment) -> bool {
    !segment.mora_cues.is_empty() && !segment.instant
}

fn reading_cues(
    segment: &LyricSegment,
    base: Range<usize>,
    base_length: usize,
    length: usize,
    timing: Range<f64>,
) -> Vec<Cue> {
    if base == (0..base_length) && has_mora(segment) {
        let mut cues = Vec::new();
        let (mut first, mut start) = (0, timing.start);
        let anchors = segment
            .mora_cues
            .iter()
            .copied()
            .filter(|&(offset, _)| offset < length)
            .map(|(offset, elapsed)| {
                (
                    offset,
                    (timing.start + elapsed).clamp(timing.start, timing.end),
                )
            })
            .chain([(length, timing.end)]);
        for (last, end) in anchors {
            if last > first {
                cues.push(Cue::new(first..last, start, end));
            }
            (first, start) = (last, end);
        }
        return cues;
    }
    let time = |offset| {
        timing.start + (timing.end - timing.start) * (offset as f64 / base_length.max(1) as f64)
    };
    vec![Cue::new(0..length, time(base.start), time(base.end))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrcplus_lyric_formats_v1::LyricDocument;

    #[test]
    fn groups_simultaneous_lyrics_and_applies_the_playback_offset() {
        let text = "[offset:125]\n[00:03.000]Voice one\n[00:01.000]Opening\n[00:03.000]Voice two\n[00:05.000]Closing";
        let lyrics = Lyrics::from_source(TimedSource {
            text: text.into(),
            document: LyricDocument::parse_lrc(text, false).unwrap(),
        });
        assert_eq!(lyrics.timeline.at(1124, lyrics.offset), None);
        let active = lyrics.timeline.at(3125, lyrics.offset);
        assert_eq!(active, Some(1));
        let group = &lyrics.lines[active.unwrap()];
        assert_eq!(
            group
                .visible(true)
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            ["Voice one", "Voice two"]
        );
    }

    #[test]
    fn karaoke_uses_character_ranges_and_keeps_inline_reading_anchors() {
        let line = LyricLine {
            start: 1.0,
            text: "🎵歌\nSong".into(),
            has_karaoke: true,
            translation_lines: vec![1],
            segments: vec![
                LyricSegment::new(1.0, "🎵".into()),
                LyricSegment {
                    start: 2.0,
                    text: "歌".into(),
                    ruby: Some("うた".into()),
                    ..LyricSegment::default()
                },
            ],
            ..LyricLine::default()
        };
        let group = Group {
            start: line.start,
            rows: rows(&line, Some(4.0)),
        };
        let row = group.visible(false).next().unwrap();
        assert_eq!(group.visible(false).count(), 1);
        assert_eq!(
            group
                .visible(true)
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            ["🎵歌", "Song"]
        );
        assert_eq!(row.cues[1].chars, 1..2);
        assert_eq!(row.readings[0].base, 1..2);
        assert_eq!(row.readings[0].text, "うた");
        assert_eq!(row.cues[0].progress(1.5), 0.5);
        assert_eq!(row.cues[1].progress(3.0), 0.5);
    }

    #[test]
    fn mora_pauses_hold_the_reading_and_base_sweeps() {
        let text =
            "[format:lrcx]\n[00:12.000]{穴|<00:12.100>あ<00:12.350><00:12.650>な}<00:12.900>";
        let lyrics = Lyrics::from_source(TimedSource {
            text: text.into(),
            document: LyricDocument::parse_lrcx(text, false).unwrap(),
        });
        let row = lyrics.lines[0].visible(true).next().unwrap();
        assert_eq!(row.cues.len(), 2);
        assert_eq!(row.cues[0].revealed(12.05), 0.0..0.0);
        assert_eq!(row.cues[0].revealed(12.5), 0.0..0.5);
        assert!(row.cues[1].revealed(12.5).is_empty());
        assert_eq!(row.readings[0].cues[0].revealed(12.5), 0.0..1.0);
        assert!(row.readings[0].cues[1].revealed(12.5).is_empty());
        assert_eq!(row.cues[1].revealed(12.9), 0.5..1.0);
    }

    #[test]
    fn multiline_styles_and_readings_use_row_local_positions() {
        let text = r"[format:lrcx]
[00:01.000]> **First**{\n}{歌|うた}{\nt}<u>Translation</u>";
        let lyrics = Lyrics::from_source(TimedSource {
            text: text.into(),
            document: LyricDocument::parse_lrcx(text, false).unwrap(),
        });
        let visible: Vec<_> = lyrics.lines[0].visible(true).collect();
        assert_eq!(visible[0].styles[0].flags, 1);
        assert_eq!(visible[1].readings[0].base, 0..1);
        assert_eq!(visible[1].text, "歌");
        assert!(visible[0].quote && visible[1].quote);
        assert!(visible[2].translation);
        assert_eq!(
            visible[2].styles[0],
            StyleSpan {
                start: 0,
                end: 11,
                flags: 8
            }
        );
    }
}
