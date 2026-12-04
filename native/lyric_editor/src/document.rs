use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use lrcplus_lyric_formats_v1::{
    merge_lines, parse_mora, scan_lrcx, shift_timing, split_line, LrcxRecord, LyricDocument,
    LyricLine, LyricSegment, StyleSpan,
};

use crate::lyric_source::TimedSource;
use crate::text_edit::{normalize_emphasis, replace_text};

fn timed_rows(source: &str) -> Option<Vec<usize>> {
    Some(
        scan_lrcx(source)?
            .into_iter()
            .filter_map(|record| match record {
                LrcxRecord::Line(line) => Some(line.source_row),
                _ => None,
            })
            .collect(),
    )
}

fn bare_line(line: &str) -> &str {
    line.trim_end_matches(['\n', '\r'])
}

fn header(line: &str, name: &str) -> bool {
    bare_line(line)
        .strip_prefix('[')
        .and_then(|line| line.split_once(':'))
        .is_some_and(|(key, value)| key == name && value.ends_with(']'))
}

fn close_time(a: f64, b: f64) -> bool {
    (a - b).abs() <= 0.000501
}

fn authored_readings(line: &LyricLine) -> Vec<(usize, usize, &str)> {
    let mut start = 0;
    let mut readings = Vec::new();
    for segment in &line.segments {
        readings.extend(
            segment
                .authored_ruby()
                .into_iter()
                .map(|(a, b, reading)| (start + a, start + b, reading)),
        );
        start += segment.text.chars().count();
    }
    readings
}

fn timed_readings(line: &LyricLine) -> Vec<(usize, f64)> {
    line.segments
        .iter()
        .flat_map(|segment| {
            segment
                .mora_cues
                .iter()
                .map(move |&(index, seconds)| (index, segment.start + seconds))
        })
        .collect()
}

fn discarded_annotations(before: &LyricLine, after: &LyricLine) -> bool {
    authored_readings(after).len() < authored_readings(before).len()
        || timed_readings(after).len() < timed_readings(before).len()
        || after.translation_lines.len() < before.translation_lines.len()
        || after.reading_groups.len() < before.reading_groups.len()
}

fn word_starts(line: &LyricLine) -> impl Iterator<Item = f64> + '_ {
    line.segments.iter().flat_map(|segment| {
        segment
            .text
            .chars()
            .filter(|&ch| ch != '\n')
            .map(|_| segment.start)
    })
}

fn compatible_edit(expected: &LyricLine, actual: &LyricLine) -> bool {
    let expected_cues = timed_readings(expected);
    let actual_cues = timed_readings(actual);
    expected.text == actual.text
        && close_time(expected.start, actual.start)
        && expected
            .end
            .is_none_or(|end| actual.end.is_some_and(|actual| close_time(end, actual)))
        && expected.style_spans == actual.style_spans
        && expected.is_blockquote == actual.is_blockquote
        && expected.translation_lines == actual.translation_lines
        && expected.reading_groups == actual.reading_groups
        && authored_readings(expected) == authored_readings(actual)
        && expected_cues.len() == actual_cues.len()
        && (!expected.has_karaoke
            || word_starts(expected)
                .zip(word_starts(actual))
                .all(|(old, new)| close_time(old, new)))
        && expected_cues
            .into_iter()
            .zip(actual_cues)
            .all(|((a, first), (b, second))| a == b && close_time(first, second))
}

struct Snapshot {
    source: String,
    document: LyricDocument,
    rows: Vec<usize>,
    ids: Vec<u64>,
}

impl Snapshot {
    fn parse(source: String) -> Result<Self, String> {
        let document = LyricDocument::parse_lrcx(&source, false).ok_or(
            "This file contains a timestamp or metadata entry the Rust LRCX engine could not read.",
        )?;
        let rows = timed_rows(&source).ok_or("Could not locate the timed lyric lines.")?;
        Ok(Self {
            source,
            document,
            ids: (0..rows.len() as u64).collect(),
            rows,
        })
    }

    fn render(&self, changed: &LyricDocument, ids: &[u64]) -> Result<String, String> {
        if &self.document == changed && self.ids == ids {
            return Ok(self.source.clone());
        }
        let canonical = changed
            .serialize_lrcx()
            .ok_or("The edited lyrics could not be encoded as LRCX.")?;
        let canonical_rows =
            timed_rows(&canonical).ok_or("The replacement lines could not be identified.")?;
        if canonical_rows.len() != changed.lines.len() || ids.len() != changed.lines.len() {
            return Err("The edited lines could not be represented in LRCX.".into());
        }
        let canonical_lines: Vec<_> = canonical.lines().collect();
        let source = self.source.trim_start_matches('\u{feff}');
        let bom = &self.source[..self.source.len() - source.len()];
        let lines: Vec<_> = source.split_inclusive('\n').collect();
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let old_indices: HashMap<_, _> = self
            .ids
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        let unchanged: Vec<_> = ids
            .iter()
            .zip(&changed.lines)
            .map(|(id, line)| {
                old_indices
                    .get(id)
                    .copied()
                    .filter(|&index| self.document.lines[index] == *line)
            })
            .collect();
        let lyric_text = |index: usize| {
            if let Some(old) = unchanged[index] {
                bare_line(lines[self.rows[old]])
            } else {
                canonical_lines[canonical_rows[index]]
            }
        };

        let plain_end = |line: &LyricLine| if line.has_karaoke { None } else { line.end };
        let groups_changed = changed.lines.len() != self.document.lines.len()
            || changed
                .lines
                .iter()
                .zip(&self.document.lines)
                .any(|(new, old)| {
                    new.reading_groups != old.reading_groups
                        || (!new.reading_groups.is_empty() && new.text != old.text)
                });
        let ends_changed = changed.lines.iter().map(plain_end).ne(self
            .document
            .lines
            .iter()
            .map(plain_end));
        let offset_changed = changed.metadata.offset_ms != self.document.metadata.offset_ms;
        let mut output = String::from(bom);
        let mut patches = BTreeMap::new();
        for (tag, changed) in [
            ("reading_groups", groups_changed),
            ("line_ends", ends_changed),
            ("offset", offset_changed),
        ] {
            if !changed {
                continue;
            }
            let replacement = canonical_lines
                .iter()
                .copied()
                .find(|line| header(line, tag));
            let mut original = lines.iter().enumerate().filter(|(_, line)| {
                if tag == "offset" {
                    line.trim()
                        .strip_prefix('[')
                        .and_then(|line| line.split_once(':'))
                        .is_some_and(|(key, value)| {
                            key.eq_ignore_ascii_case(tag) && value.ends_with(']')
                        })
                } else {
                    header(line, tag)
                }
            });
            if let Some((index, _)) = original.next() {
                patches.insert(index, replacement);
                patches.extend(original.map(|(index, _)| (index, None)));
            } else if let Some(replacement) = replacement {
                output.push_str(replacement);
                output.push_str(newline);
            }
        }
        let mut lyric_index = 0;
        for (index, &line) in lines.iter().enumerate() {
            if self.rows.get(lyric_index) == Some(&index) {
                if lyric_index < changed.lines.len() {
                    output.push_str(lyric_text(lyric_index));
                    let suffix = &line[bare_line(line).len()..];
                    let extra =
                        lyric_index + 1 == self.rows.len() && changed.lines.len() > self.rows.len();
                    if extra {
                        for following in lyric_index + 1..changed.lines.len() {
                            output.push_str(if suffix.is_empty() { newline } else { suffix });
                            output.push_str(lyric_text(following));
                        }
                    }
                    output.push_str(suffix);
                }
                lyric_index += 1;
                continue;
            }
            match patches.get(&index) {
                None => output.push_str(line),
                Some(Some(replacement)) => {
                    output.push_str(replacement);
                    output.push_str(&line[bare_line(line).len()..]);
                }
                Some(None) => {}
            }
        }
        if self.rows.is_empty() {
            for index in 0..changed.lines.len() {
                if output.len() > bom.len() && !output.ends_with('\n') {
                    output.push_str(newline);
                }
                output.push_str(lyric_text(index));
                output.push_str(newline);
            }
        }

        let reopened = LyricDocument::parse_lrcx(&output, false)
            .ok_or("The edited document could not be reopened as LRCX.")?;
        if reopened.metadata != changed.metadata || reopened.lines.len() != changed.lines.len() {
            return Err(
                "The edited document did not reopen with the same lines and metadata.".into(),
            );
        }
        for (index, (expected, actual)) in changed.lines.iter().zip(&reopened.lines).enumerate() {
            let supported = if unchanged[index].is_some() {
                expected == actual
            } else {
                compatible_edit(expected, actual)
            };
            if !supported {
                return Err(format!(
                    "Line {} would lose text, timing, or annotations when saved as LRCX.",
                    index + 1
                ));
            }
        }
        Ok(output)
    }
}

struct Change {
    first: usize,
    before: Vec<(u64, LyricLine)>,
    after: Vec<(u64, LyricLine)>,
    selection: (Option<usize>, Option<usize>),
    offset: (f64, f64),
}

pub struct EditorDocument {
    path: Option<PathBuf>,
    original: Snapshot,
    document: LyricDocument,
    ids: Vec<u64>,
    next_id: u64,
    undo: Vec<Change>,
    redo: Vec<Change>,
}

impl EditorDocument {
    pub fn new() -> Self {
        let original = Snapshot {
            source: "[format:LRCX]\n[version:1]\n".into(),
            document: LyricDocument::default(),
            rows: Vec::new(),
            ids: Vec::new(),
        };
        Self::from_snapshot(None, original)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        require_lrcx(path)?;
        let path = fs::canonicalize(path).map_err(file_error("open", path))?;
        let raw = fs::read_to_string(&path).map_err(file_error("read", &path))?;
        let original = Snapshot::parse(raw)?;
        Ok(Self::from_snapshot(Some(path), original))
    }

    pub fn import_lrc(path: &Path) -> Result<Self, String> {
        let source = TimedSource::load(path)?;
        let mut text = source
            .document
            .serialize_lrcx()
            .ok_or("Could not convert these lyrics into an LRCX draft.")?;
        let headers: String = ["ti", "ar", "al", "by"]
            .into_iter()
            .filter_map(|name| source.tag(name).map(|value| format!("[{name}:{value}]\n")))
            .collect();
        let body = text.find('\n').map_or(0, |index| index + 1);
        text.insert_str(body, &headers);
        Ok(Self::from_snapshot(None, Snapshot::parse(text)?))
    }

    fn from_snapshot(path: Option<PathBuf>, original: Snapshot) -> Self {
        Self {
            document: original.document.clone(),
            ids: original.ids.clone(),
            next_id: original.ids.len() as u64,
            original,
            path,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn lines(&self) -> &[LyricLine] {
        &self.document.lines
    }

    pub fn offset_ms(&self) -> f64 {
        self.document.metadata.offset_ms
    }

    pub fn attached_audio(&self) -> Option<PathBuf> {
        let value = self
            .original
            .source
            .trim_start_matches('\u{feff}')
            .lines()
            .find_map(|line| {
                let (key, value) = line
                    .trim_end()
                    .strip_prefix('[')?
                    .strip_suffix(']')?
                    .split_once(':')?;
                key.eq_ignore_ascii_case("attach")
                    .then_some(value.trim())
                    .filter(|value| !value.is_empty())
            })?;
        let path = Path::new(value);
        Some(self.path()?.parent()?.join(path))
    }

    pub fn dirty(&self) -> bool {
        self.document != self.original.document || self.ids != self.original.ids
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn apply(
        &mut self,
        index: usize,
        text: String,
        start: f64,
        allow_reading_loss: impl FnOnce() -> bool,
    ) -> Result<bool, String> {
        let before = self.document.lines[index].clone();
        if !start.is_finite() || !(0.0..1e12).contains(&start) {
            return Err("Enter a non-negative start time in seconds or MM:SS.mmm.".into());
        }
        let mut after = before.clone();
        if start != before.start {
            after = shift_timing(vec![after], (start - before.start) * 1000.0, 0, 0)
                .and_then(|mut lines| lines.pop())
                .ok_or("This change would move a word or end time before 00:00.000.")?;
        }
        replace_text(&mut after, text);
        if after == before {
            return Ok(true);
        }
        if discarded_annotations(&before, &after) && !allow_reading_loss() {
            return Ok(false);
        }
        self.replace_rows(
            index,
            1,
            vec![(self.ids[index], after)],
            (Some(index), Some(index)),
        );
        Ok(true)
    }

    fn rows(&self, first: usize, count: usize) -> Vec<(u64, LyricLine)> {
        self.ids[first..first + count]
            .iter()
            .copied()
            .zip(self.document.lines[first..first + count].iter().cloned())
            .collect()
    }

    fn record(&mut self, change: Change) {
        self.replay(&change, true);
        self.redo.clear();
        self.undo.push(change);
    }

    fn replace_rows(
        &mut self,
        first: usize,
        count: usize,
        after: Vec<(u64, LyricLine)>,
        selection: (Option<usize>, Option<usize>),
    ) {
        self.record(Change {
            first,
            before: self.rows(first, count),
            after,
            selection,
            offset: (self.offset_ms(), self.offset_ms()),
        });
    }

    fn replay(&mut self, change: &Change, forward: bool) {
        let (current, replacement) = if forward {
            (&change.before, &change.after)
        } else {
            (&change.after, &change.before)
        };
        let range = change.first..change.first + current.len();
        self.ids
            .splice(range.clone(), replacement.iter().map(|(id, _)| *id));
        self.document
            .lines
            .splice(range, replacement.iter().map(|(_, line)| line.clone()));
        self.document.metadata.offset_ms = if forward {
            change.offset.1
        } else {
            change.offset.0
        };
    }

    pub fn undo(&mut self) -> Option<Option<usize>> {
        let change = self.undo.pop()?;
        let selected = change.selection.0;
        self.replay(&change, false);
        self.redo.push(change);
        Some(selected)
    }

    pub fn redo(&mut self) -> Option<Option<usize>> {
        let change = self.redo.pop()?;
        let selected = change.selection.1;
        self.replay(&change, true);
        self.undo.push(change);
        Some(selected)
    }

    pub fn add_line(&mut self, anchor: Option<usize>) -> usize {
        let index = anchor.map_or(0, |index| index + 1);
        let start = anchor.map_or(0.0, |index| self.lines()[index].start + 1.0);
        let line = LyricLine {
            start,
            segments: vec![LyricSegment::new(start, String::new())],
            ..Default::default()
        };
        self.insert_line(anchor, index, line);
        index
    }

    pub fn duplicate_line(&mut self, index: usize) -> usize {
        self.insert_line(Some(index), index + 1, self.lines()[index].clone());
        index + 1
    }

    fn insert_line(&mut self, anchor: Option<usize>, index: usize, line: LyricLine) {
        let id = self.next_id;
        self.next_id += 1;
        self.replace_rows(index, 0, vec![(id, line)], (anchor, Some(index)));
    }

    pub fn delete_line(&mut self, index: usize) -> Option<usize> {
        let next = self
            .lines()
            .len()
            .checked_sub(2)
            .map(|last| index.min(last));
        self.replace_rows(index, 1, Vec::new(), (Some(index), next));
        next
    }

    pub fn move_line(&mut self, index: usize, direction: isize) -> usize {
        let Some(next) = index
            .checked_add_signed(direction)
            .filter(|&row| row < self.lines().len())
        else {
            return index;
        };
        let first = index.min(next);
        let mut rows = self.rows(first, 2);
        rows.swap(0, 1);
        self.replace_rows(first, 2, rows, (Some(index), Some(next)));
        next
    }

    pub fn split_line(
        &mut self,
        index: usize,
        position: usize,
        confirm_loss: impl FnOnce() -> bool,
    ) -> Result<usize, String> {
        let line = &self.lines()[index];
        let end = self
            .lines()
            .iter()
            .filter(|other| other.start > line.start)
            .map(|other| other.start)
            .min_by(f64::total_cmp);
        let (mut left, mut right) = split_line(line, position, end, proportional_reading).ok_or(
            "Place the cursor between two non-empty parts of the lyric with valid timing.",
        )?;
        if timed_readings(&left).len() + timed_readings(&right).len() < timed_readings(line).len()
            && !confirm_loss()
        {
            return Ok(index);
        }
        normalize_emphasis(&mut left);
        normalize_emphasis(&mut right);
        let id = self.next_id;
        self.next_id += 1;
        self.replace_rows(
            index,
            1,
            vec![(self.ids[index], left), (id, right)],
            (Some(index), Some(index + 1)),
        );
        Ok(index + 1)
    }

    pub fn merge_next(&mut self, index: usize, newline: bool) -> Result<(), String> {
        let first = self.lines().get(index).ok_or("Select a lyric to merge.")?;
        let next = self
            .lines()
            .get(index + 1)
            .ok_or("There is no following lyric to merge.")?;
        let separator =
            if newline || !first.translation_lines.is_empty() || !next.translation_lines.is_empty()
            {
                "\n"
            } else {
                " "
            };
        let mut merged = merge_lines(vec![first.clone(), next.clone()], separator)
            .ok_or("Put the two lyrics in timestamp order before merging.")?;
        normalize_emphasis(&mut merged);
        self.replace_rows(
            index,
            2,
            vec![(self.ids[index], merged)],
            (Some(index), Some(index)),
        );
        Ok(())
    }

    pub fn shift_all(&mut self, milliseconds: f64, selected: Option<usize>) -> Result<(), String> {
        if milliseconds == 0.0 || self.lines().is_empty() {
            return Ok(());
        }
        let shifted = shift_timing(
            self.lines().to_vec(),
            milliseconds,
            0,
            self.lines().len() - 1,
        )
        .ok_or("The shift would move a lyric or word before 00:00.000.")?;
        self.replace_rows(
            0,
            shifted.len(),
            self.ids.iter().copied().zip(shifted).collect(),
            (selected, selected),
        );
        Ok(())
    }

    pub fn set_offset(&mut self, milliseconds: f64, selected: Option<usize>) {
        if milliseconds != self.offset_ms() {
            self.record(Change {
                first: 0,
                before: Vec::new(),
                after: Vec::new(),
                selection: (selected, selected),
                offset: (self.offset_ms(), milliseconds),
            });
        }
    }

    pub fn edit_word(
        &mut self,
        row: usize,
        word: usize,
        start: f64,
        reading: Option<&str>,
    ) -> Result<(), String> {
        let mut line = self.lines()[row].clone();
        let original = &line.segments[word];
        if !start.is_finite() || !(line.start..1e12).contains(&start) {
            return Err("The word must start at or after the lyric start.".into());
        }
        let on_row = |segment: &&LyricSegment| {
            segment.visual_line == original.visual_line && segment.text != "\n"
        };
        let previous = line.segments[..word].iter().rev().find(on_row);
        let next = line.segments[word + 1..].iter().find(on_row);
        let end = [original.end, next.map(|next| next.start), line.end]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
        let mut edited = original.clone();
        if start != original.start {
            if previous.is_some_and(|word| start < word.end.unwrap_or(word.start))
                || end.is_some_and(|end| start > end)
            {
                return Err("The word start must fit between its surrounding timestamps.".into());
            }
            edited.start = start;
            edited.needs_timing_review = false;
            line.has_karaoke = true;
        }
        if let Some(raw) = reading {
            let raw = raw.trim();
            if raw.contains(['{', '}', '\r', '\n'])
                || (!raw.is_empty() && original.text.contains(['{', '}', '|', '\n']))
            {
                return Err("This word or furigana contains characters reserved by LRCX.".into());
            }
            let (reading, cues) = parse_mora(raw, start).ok_or("Enter valid mora timestamps.")?;
            if cues.len() != raw.matches('<').count() || reading.contains(['<', '>']) {
                return Err(
                    "Use increasing mora timestamps such as <00:03.125> within the reading.".into(),
                );
            }
            edited.ruby = (!reading.is_empty()).then_some(reading);
            edited.ruby_source = edited.ruby.as_ref().map(|_| "manual".into());
            edited.ruby_spans = edited
                .ruby
                .iter()
                .map(|reading| (0, edited.text.chars().count(), reading.clone()))
                .collect();
            edited.mora_cues = cues;
            line.has_karaoke |= !edited.mora_cues.is_empty();
        }
        if (start != original.start || reading.is_some())
            && end.is_some_and(|end| {
                edited
                    .mora_cues
                    .iter()
                    .any(|&(_, elapsed)| start + elapsed > end + 0.000001)
            })
        {
            return Err("A mora timestamp would fall after the end of the word.".into());
        }
        if edited != *original {
            line.segments[word] = edited;
            self.replace_rows(row, 1, vec![(self.ids[row], line)], (Some(row), Some(row)));
        }
        Ok(())
    }

    pub fn toggle_format(&mut self, row: usize, flag: u8) {
        let mut line = self.lines()[row].clone();
        if flag == 0 {
            line.is_blockquote = !line.is_blockquote;
        } else {
            let chars: Vec<_> = line.text.chars().collect();
            let Some(first) = chars.iter().position(|ch| !ch.is_whitespace()) else {
                return;
            };
            let last = chars.iter().rposition(|ch| !ch.is_whitespace()).unwrap();
            let mut styles = vec![0; line.text.chars().count()];
            for span in &line.style_spans {
                if let Some(range) = styles.get_mut(span.start..span.end) {
                    for value in range {
                        *value |= span.flags;
                    }
                }
            }
            let remove = styles[first..=last].iter().all(|&value| value & flag != 0);
            let mut spans: Vec<StyleSpan> = Vec::new();
            for (index, value) in styles.into_iter().enumerate() {
                let value = if remove {
                    value & !flag
                } else if (first..=last).contains(&index) {
                    value | flag
                } else {
                    value
                };
                if value != 0 {
                    if let Some(last) = spans
                        .last_mut()
                        .filter(|span| span.end == index && span.flags == value)
                    {
                        last.end += 1;
                    } else {
                        spans.push(StyleSpan {
                            start: index,
                            end: index + 1,
                            flags: value,
                        });
                    }
                }
            }
            line.style_spans = spans;
            normalize_emphasis(&mut line);
        }
        self.replace_rows(row, 1, vec![(self.ids[row], line)], (Some(row), Some(row)));
    }

    pub fn replace_all(
        &mut self,
        needle: &str,
        replacement: &str,
        selected: Option<usize>,
        confirm_loss: impl FnOnce() -> bool,
    ) -> usize {
        if needle.is_empty() || needle == replacement {
            return 0;
        }
        let mut rows = self.rows(0, self.lines().len());
        let mut total = 0;
        let mut loses_annotations = false;
        for ((_, after), before) in rows.iter_mut().zip(self.lines()) {
            let count = before.text.matches(needle).count();
            if count != 0 {
                total += count;
                replace_text(after, before.text.replace(needle, replacement));
                loses_annotations |= discarded_annotations(before, after);
            }
        }
        if total == 0 || (loses_annotations && !confirm_loss()) {
            return 0;
        }
        self.replace_rows(0, rows.len(), rows, (selected, selected));
        total
    }

    pub fn save(&mut self, destination: &Path) -> Result<(), String> {
        require_lrcx(destination)?;
        let path = fs::canonicalize(destination).unwrap_or_else(|_| destination.to_owned());
        if self.path() == Some(path.as_path())
            && fs::read(&path).as_deref().ok() != Some(self.original.source.as_bytes())
        {
            return Err(
                "The lyric changed on disk. Reopen it or save your edits to another file.".into(),
            );
        }
        let output = self.original.render(&self.document, &self.ids)?;
        let mut snapshot = Snapshot::parse(output)?;
        snapshot.ids.clone_from(&self.ids);
        save_with_backup(&path, snapshot.source.as_bytes())
            .map_err(file_error("save", destination))?;
        self.document = snapshot.document.clone();
        self.original = snapshot;
        self.path = Some(fs::canonicalize(&path).unwrap_or(path));
        Ok(())
    }
}

fn proportional_reading(
    base: &str,
    reading: &str,
    start: usize,
    end: usize,
) -> Option<Option<String>> {
    let mut boundaries = vec![0];
    for (byte, ch) in reading.char_indices() {
        let end = byte + ch.len_utf8();
        if byte > 0 && "ぁぃぅぇぉゃゅょゎァィゥェォャュョヮ\u{3099}\u{309a}".contains(ch)
        {
            *boundaries.last_mut().unwrap() = end;
        } else {
            boundaries.push(end);
        }
    }
    let units = boundaries.len() - 1;
    let width = base.chars().count().max(1);
    let first = boundaries[units * start / width];
    let last = boundaries[units * end / width];
    Some((first < last).then(|| reading[first..last].to_owned()))
}

fn require_lrcx(path: &Path) -> Result<(), String> {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lrcx"))
    {
        Ok(())
    } else {
        Err("Choose an .lrcx file.".into())
    }
}

fn file_error<'a>(action: &'a str, path: &'a Path) -> impl FnOnce(io::Error) -> String + 'a {
    move |error| format!("Could not {action} {}.\n{error}", path.display())
}

fn save_with_backup(path: &Path, contents: &[u8]) -> io::Result<()> {
    match fs::read(path) {
        Ok(previous) => {
            let mut backup = path.as_os_str().to_os_string();
            backup.push(".bak");
            atomic_write(Path::new(&backup), &previous)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    atomic_write(path, contents)
}

fn atomic_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    let (temporary, mut file) = loop {
        let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let name = OsString::from(format!(".lrcplus-{}-{suffix}.tmp", std::process::id()));
        let temporary = path.with_file_name(name);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const RICH: &str = concat!(
        "\u{feff}[format:LRCX]\r\n[attach:recording.wav]\r\n[ar:Artist]\r\n",
        "[reading_groups:{\"1\":[[0,4,\"Word\"]]}]\r\n[line_ends:{\"1\":8000}]\r\n",
        "[00:01.000]> **{音|お<00:01.250><00:01.500>と}**<00:02.000>{\\nt}<00:02.300>Sound<00:03.000>\r\n",
        "# session note\r\n[00:06.000]Word tail"
    );

    #[test]
    fn rewriting_one_line_keeps_other_source_rows_and_updates_only_its_metadata() {
        let saved = Snapshot::parse(RICH.into()).unwrap();
        let mut document = saved.document.clone();
        replace_text(&mut document.lines[1], "A Word tail!".into());
        document.lines[1].end = Some(8.5);
        let rendered = saved.render(&document, &saved.ids).unwrap();
        assert!(rendered.contains("[attach:recording.wav]\r\n[ar:Artist]\r\n"));
        assert!(rendered.contains("\r\n# session note\r\n"));
        assert!(rendered.contains("{\"1\":[[2,6,\"Word\"]]}"));
        assert!(rendered.contains("[line_ends:{\"1\":8500}]\r\n"));
        assert!(rendered.ends_with("[00:06.000]A Word tail!"));
        let reopened = Snapshot::parse(rendered).unwrap();
        assert_eq!(reopened.document.lines[0], saved.document.lines[0]);
    }

    #[test]
    fn editing_translation_keeps_other_words_mora_and_formatting() {
        let saved = Snapshot::parse(RICH.into()).unwrap();
        let mut document = saved.document.clone();
        replace_text(&mut document.lines[0], "音\nSound!".into());
        let rendered = saved.render(&document, &saved.ids).unwrap();
        let reopened = Snapshot::parse(rendered).unwrap();
        let first = &reopened.document.lines[0];
        assert_eq!(first.text, "音\nSound!");
        assert!(first.is_blockquote);
        assert_eq!(first.segments[0].mora_cues, [(1, 0.25), (1, 0.5)]);
        assert_eq!(first.style_spans, saved.document.lines[0].style_spans);
        assert_eq!(first.translation_lines, [1]);
        assert_eq!(first.segments.last().unwrap().start, 2.3);
    }

    #[test]
    fn moving_and_duplicating_lyrics_remaps_headers_and_keeps_source_rows() {
        let original = Snapshot::parse(RICH.into()).unwrap();
        let mut editor = EditorDocument::from_snapshot(None, original);
        assert_eq!(editor.move_line(1, -1), 0);
        assert_eq!(editor.duplicate_line(0), 1);
        let rendered = editor
            .original
            .render(&editor.document, &editor.ids)
            .unwrap();
        assert!(rendered.contains("[attach:recording.wav]\r\n[ar:Artist]\r\n"));
        assert!(rendered.contains("# session note\r\n"));
        assert!(rendered.contains("[line_ends:{\"0\":8000,\"1\":8000}]"));
        let reopened = Snapshot::parse(rendered).unwrap();
        assert_eq!(reopened.document, editor.document);
        assert_eq!(editor.undo(), Some(Some(0)));
        assert_eq!(editor.undo(), Some(Some(1)));
        assert!(!editor.dirty());
        assert_eq!(editor.redo(), Some(Some(0)));
        assert_eq!(editor.delete_line(0), Some(0));
        assert_eq!(editor.lines()[0].text, "音\nSound");
    }

    #[test]
    fn editing_word_timing_and_furigana_keeps_the_rest_of_the_lyric() {
        let original = Snapshot::parse(RICH.into()).unwrap();
        let mut editor = EditorDocument::from_snapshot(None, original);
        editor.edit_word(0, 0, 1.125, None).unwrap();
        let sound = editor.lines()[0].segments.len() - 1;
        assert!(editor.edit_word(0, sound, 3.1, None).is_err());
        assert!(editor
            .edit_word(0, sound, 2.5, Some("サ<00:03.125>ウンド"))
            .is_err());
        assert!(editor
            .edit_word(0, sound, 2.5, Some("サ<00:02.750>"))
            .is_err());
        editor
            .edit_word(0, sound, 2.5, Some("サ<00:02.750>ウンド"))
            .unwrap();
        let rendered = editor
            .original
            .render(&editor.document, &editor.ids)
            .unwrap();
        let reopened = Snapshot::parse(rendered).unwrap();
        let line = &reopened.document.lines[0];
        assert_eq!(line.start, 1.0);
        assert_eq!(line.end, Some(3.0));
        assert_eq!(line.translation_lines, [1]);
        assert_eq!(line.segments[0].mora_cues, [(1, 0.25), (1, 0.5)]);
        assert_eq!(line.segments[sound].start, 2.5);
        assert_eq!(line.segments[sound].authored_ruby(), [(0, 5, "サウンド")]);
        assert_eq!(line.segments[sound].mora_cues, [(1, 0.25)]);
        assert_eq!(editor.undo(), Some(Some(0)));
        assert!(editor.lines()[0].segments[sound].authored_ruby().is_empty());
    }

    #[test]
    fn new_document_round_trips_split_merge_styles_search_and_timing() {
        let mut editor = EditorDocument::new();
        let row = editor.add_line(None);
        assert!(editor
            .apply(row, " Hello world ".into(), 1.0, || true)
            .unwrap());
        editor.toggle_format(row, 1);
        assert_eq!(editor.split_line(0, 7, || false), Ok(1));
        editor.merge_next(0, false).unwrap();
        assert_eq!(editor.replace_all("world", "planet", Some(0), || false), 1);
        editor.shift_all(250.0, Some(0)).unwrap();
        editor.set_offset(-125.0, Some(0));
        let rendered = editor
            .original
            .render(&editor.document, &editor.ids)
            .unwrap();
        let reopened = Snapshot::parse(rendered).unwrap();
        assert_eq!(reopened.document.lines[0].start, 1.25);
        assert!(reopened.document.lines[0].text.contains("planet"));
        assert!(!reopened.document.lines[0].style_spans.is_empty());
        assert_eq!(reopened.document.metadata.offset_ms, -125.0);
    }

    #[test]
    fn removing_all_lyrics_keeps_metadata_and_can_be_undone() {
        let original = Snapshot::parse(RICH.into()).unwrap();
        let mut editor = EditorDocument::from_snapshot(None, original);
        editor.delete_line(1);
        assert_eq!(editor.delete_line(0), None);
        let rendered = editor
            .original
            .render(&editor.document, &editor.ids)
            .unwrap();
        assert!(rendered.contains("# session note\r\n"));
        assert!(timed_rows(&rendered).unwrap().is_empty());
        assert_eq!(editor.undo(), Some(Some(0)));
        assert_eq!(editor.lines()[0].text, "音\nSound");
        assert_eq!(editor.redo(), Some(None));
    }
}
