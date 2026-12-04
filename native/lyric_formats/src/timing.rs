use std::collections::HashMap;

use crate::LyricLine;

fn valid_time(
    value: f64,
    duration: Option<f64>,
    offset: f64,
    label: &str,
    report: &mut impl FnMut(String),
) -> bool {
    if !value.is_finite() || value < 0.0 {
        report(format!("{label} must be a finite, non-negative timestamp."));
        return false;
    }
    let audio_time = value + offset;
    if audio_time < -0.001 {
        report(format!("{label} is before the audio starts."));
    }
    if duration.is_some_and(|duration| audio_time > duration + 0.001) {
        report(format!("{label} is beyond the audio duration."));
    }
    true
}

/// Check timing in source order, retaining simultaneous lyrics and visual rows.
pub fn validate_timing(
    lines: &[LyricLine],
    duration_ms: Option<f64>,
    offset_ms: f64,
) -> Vec<(usize, String)> {
    let offset = offset_ms / 1000.0;
    let duration = duration_ms
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value / 1000.0);
    let mut issues = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let mut report = |message: String| issues.push((index, message));
        let start_ok = valid_time(line.start, duration, offset, "Line start", &mut report);
        let end = line
            .end
            .filter(|&end| valid_time(end, duration, offset, "Line end", &mut report));
        if start_ok && end.is_some_and(|end| end < line.start) {
            report("Line end is before its start.".into());
        }
        if start_ok
            && index > 0
            && line.start < lines[index - 1].start
            && lines[index - 1].start.is_finite()
        {
            report("Line starts before the previous line in source order.".into());
        }
        if let (Some(end), Some(next)) = (end, lines.get(index + 1)) {
            if next.start.is_finite() && end > next.start {
                report("Line overlaps the next line; check whether this is intentional.".into());
            }
        }

        let mut previous_by_row = HashMap::new();
        for (number, segment) in line.segments.iter().enumerate() {
            let label = format!("Segment {}", number + 1);
            let segment_start_ok = valid_time(
                segment.start,
                duration,
                offset,
                &format!("{label} start"),
                &mut report,
            );
            let segment_end = segment.end.filter(|&value| {
                valid_time(
                    value,
                    duration,
                    offset,
                    &format!("{label} end"),
                    &mut report,
                )
            });
            if segment_start_ok && start_ok && segment.start < line.start {
                report(format!("{label} starts before the lyric line."));
            }
            if segment_start_ok && segment_end.is_some_and(|value| value < segment.start) {
                report(format!("{label} end is before its start."));
            }
            if let Some(end) = end {
                if segment_start_ok && segment.start > end {
                    report(format!("{label} starts after the lyric line ends."));
                }
                if segment_end.is_some_and(|value| value > end) {
                    report(format!("{label} ends after the lyric line ends."));
                }
            }
            if let Some(previous) = previous_by_row.insert(segment.visual_line, segment) {
                if segment_start_ok {
                    if previous.start.is_finite() && segment.start < previous.start {
                        report(format!(
                            "{label} starts before the previous segment on its visual row."
                        ));
                    } else if previous
                        .end
                        .is_some_and(|end| end.is_finite() && end > segment.start)
                    {
                        report(format!(
                            "{label} overlaps the previous segment on its visual row."
                        ));
                    }
                }
            }
        }
        if line.has_karaoke
            && !line
                .segments
                .iter()
                .flat_map(|segment| segment.text.bytes())
                .eq(line.text.bytes())
        {
            report("Karaoke segment text does not match the lyric text.".into());
        }
    }
    issues
}
