import re
import json

from dataclasses import replace
from pathlib import Path

from lyrics import native_formats
from lyrics.loader import load_lyrics
from lyrics.lrcx_parser import get_lrcx_offset
from lyrics.furigana import build_furigana_segments
from lyrics.models import LyricSegment
from lyrics.line_breaks import encode_line_breaks, reading_source
from lyrics.formatting import _format_emphasis_python
from lyrics.reading_groups import valid_reading_groups
from core.file_io import atomic_write_text


def format_timestamp(seconds: float) -> str:
    seconds = max(0.0, float(seconds))
    minutes = int(seconds // 60)
    remainder = seconds - minutes * 60
    return f"{minutes:02d}:{remainder:06.3f}"


def format_mora_reading(reading, start, cues):
    result = native_formats.format_mora(reading, start, cues)
    return _format_mora_python(reading, start, cues) if result is None else result


def _format_mora_python(reading, start, cues):
    parts = []
    cursor = 0
    for offset, elapsed in cues:
        parts.extend((reading[cursor:offset], f"<{format_timestamp(start + elapsed)}>"))
        cursor = offset
    parts.append(reading[cursor:])
    return "".join(parts)


def _escape_lrc_text(text: str) -> str:
    return str(text).replace("\n", " ")


def _manual_segments(line, manual_overrides):
    """Return display-token segments with only explicit manual readings changed.

    Manual overrides are stored by the FuriganaWidget as:
        {full_lyric_text: {token_index: reading}}

    The writer therefore rebuilds the same display tokens, applies only those
    explicit indexes, and leaves every other token's reading untouched.
    """
    overrides = (
        manual_overrides.get(line.text, {})
        if manual_overrides
        else {}
    )

    # Karaoke timing is authoritative. Never retokenize an explicitly timed
    # line just because the Furigana widget has manual overrides: rebuilding
    # from linguistic tokens destroys the karaoke boundaries before the LRCX
    # serializer ever sees them.
    if getattr(line, "has_karaoke", False):
        return (
            list(line.segments)
            if line.segments
            else [LyricSegment(line.start, line.text)]
        )

    # Plain .lrc lines have no segments. They still need one literal
    # segment so every lyric survives LRC -> LRCX conversion.
    if not overrides:
        return (
            list(line.segments)
            if line.segments
            else [LyricSegment(line.start, line.text)]
        )

    try:
        tokens = build_furigana_segments(reading_source(line.text, line.translation_lines))
    except Exception:
        # If tokenization fails, do not destroy existing LRCX data.
        return list(line.segments) or [
            LyricSegment(line.start, line.text)
        ]

    # Map existing LRCX segments onto character positions so manual edits can
    # coexist with already-timed/ruby-tagged LRCX content.
    existing = list(line.segments)
    existing_ranges = []
    offset = 0

    for segment in existing:
        start = offset
        end = start + len(segment.text)
        existing_ranges.append((start, end, segment))
        offset = end

    result = []
    offset = 0

    for index, token in enumerate(tokens):
        text = token.get("text", "")
        token_start = offset
        token_end = token_start + len(text)
        offset = token_end

        source = None
        for start, end, segment in existing_ranges:
            if start <= token_start < end or (
                token_start == start and token_end == end
            ):
                source = segment
                break

        start_time = source.start if source is not None else line.start

        # Preserve existing explicit ruby by default.
        ruby = source.ruby if (
            source is not None
            and source.text == text
        ) else None

        # Only an explicitly edited token gets replaced/appended.
        if index in overrides:
            value = overrides[index]
            ruby = (
                value.strip()
                if isinstance(value, str) and value.strip()
                else None
            )

        result.append(
            LyricSegment(
                start=start_time,
                text=text,
                ruby=ruby,
            )
        )

    return result or [LyricSegment(line.start, line.text)]


def _generation_mode_tag(generation_mode):
    """Serialize built-in or Plugin API v2 reading provider modes."""
    mode = str(generation_mode or "").strip().lower()
    aliases = {"jyut": "jyutping"}
    mode = aliases.get(mode, mode)
    if re.fullmatch(r"[a-z0-9][a-z0-9_.-]*", mode):
        return f"[g:{mode}]"
    return None


def serialize_lrc(lines, generation_mode=None) -> str:
    if native_formats.available():
        lines = list(lines)
        result = native_formats.write_lrc(generation_mode, lines)
        if result is not None:
            return result
    tag = _generation_mode_tag(generation_mode)
    header = tag + "\n" if tag else ""
    return header + "".join(
        f"[{format_timestamp(line.start)}]{_escape_lrc_text(line.text)}\n"
        for line in lines
    )


def _authored_ruby(segment):
    if not segment.text:
        return []
    spans = list(getattr(segment, "ruby_spans", []) or [])
    if not spans and segment.ruby and getattr(segment, "ruby_source", None) != "generated":
        return [(0, len(segment.text), segment.ruby)]
    return spans


def _prepare_lrcx_segments(line):
    """Encode inline markup independently of the timing boundaries."""
    result = []
    text_offset = 0
    visual_row = 0
    for segment in _manual_segments(line, None):
        text = segment.text
        if text == "":
            result.append((segment, "", False, False))
            continue
        ruby_spans = _authored_ruby(segment)
        has_mora = False
        if segment.mora_cues and len(ruby_spans) == 1:
            a, b, reading = ruby_spans[0]
            if (a, b) == (0, len(text)):
                ruby_spans = [(a, b, _format_mora_python(reading, segment.start, segment.mora_cues))]
                has_mora = True
        markup = _format_emphasis_python(text, line.style_spans, text_offset, ruby_spans)
        text_offset += len(text)
        result.append((segment, encode_line_breaks(markup, line.translation_lines, visual_row),
                       markup == "\n", has_mora))
        visual_row += markup.count("\n")
    return result


def serialize_lrcx(lines, manual_overrides=None, offset_ms=0.0, generation_mode=None) -> str:
    lines = list(lines)
    if manual_overrides:
        lines = [
            replace(line, segments=_manual_segments(line, manual_overrides))
            if not line.has_karaoke and manual_overrides.get(line.text) else line
            for line in lines
        ]
    result = native_formats.write_document(lines, float(offset_ms), generation_mode)
    if result is not None:
        return result
    return _serialize_lrcx_python(lines, offset_ms, generation_mode)


def _serialize_lrcx_python(lines, offset_ms, generation_mode):
    output = ["[format:LRCX]", "[version:1]"]
    groups = {str(index): [[a, b, line.text[a:b]] for a, b in valid_reading_groups(line.text, line.reading_groups)]
              for index, line in enumerate(lines) if line.reading_groups}
    if groups:
        output.append("[reading_groups:" + json.dumps(groups, ensure_ascii=False, separators=(",", ":")) + "]")
    line_ends = {str(index): round(line.end * 1000) for index, line in enumerate(lines)
                 if not line.has_karaoke and not line.end_inferred and
                 line.end is not None and line.end >= line.start}
    if line_ends:
        output.append("[line_ends:" + json.dumps(line_ends, separators=(",", ":")) + "]")
    tag = _generation_mode_tag(generation_mode)
    if tag:
        output.append(tag)
    if abs(float(offset_ms)) > 0.0001:
        output.append(f"[offset:{float(offset_ms):.0f}]")

    prepared = [(line, _prepare_lrcx_segments(line)) for line in lines]
    header = "\n".join(output) + "\n"
    return header + _write_lrcx_python(prepared)


def _write_lrcx_python(lines):
    output = []
    for line, segments in lines:
        prefix = f"[{format_timestamp(line.start)}]"
        if line.is_blockquote:
            prefix += "> "
        parts = []
        active_timestamp = line.start
        has_karaoke_marker = False

        # Karaoke is an explicit document property. In particular, automatic
        # separation may create several chunks that initially share the same
        # timestamp; those boundaries are still real and must survive a save.
        preserve_karaoke_boundaries = bool(
            getattr(line, "has_karaoke", False)
        )

        for segment_index, (segment, text, is_break, has_mora) in enumerate(segments):
            if segment.text == "":
                continue
            has_karaoke_marker |= has_mora
            if is_break:
                parts.append(text)
                continue

            # Ruby is serialized inside the existing karaoke chunk, so it
            # never creates or changes karaoke boundaries.
            if segment.start != active_timestamp or (preserve_karaoke_boundaries and segment_index > 0):
                parts.append(f"<{format_timestamp(segment.start)}>")
                active_timestamp = segment.start
                has_karaoke_marker = True

            if getattr(segment, "instant", False):
                parts.append("<instant>")
                has_karaoke_marker = True
            parts.append(text)

            # End timestamps are karaoke structure only. Reading generation
            # can calculate internal ends, but those must never be serialized
            # into ordinary LRCX text.
            if preserve_karaoke_boundaries:
                end_time = getattr(segment, "end", None)
                next_segment = (
                    segments[segment_index + 1][0]
                    if segment_index + 1 < len(segments)
                    else None
                )
                next_start = next_segment.start if next_segment is not None else None
                if end_time is not None:
                    end_time = float(end_time)
                    # Never serialize an end boundary that goes backwards from
                    # this chunk's start. Such a value is stale editor state,
                    # not a valid LRCX boundary, and would appear as a phantom
                    # timestamp inside the lyric text.
                    if end_time < float(segment.start):
                        end_time = None
                    if end_time is not None:
                        if next_segment is not None and next_segment.text == "\n":
                            # A newline consumes the following timestamp's
                            # content. Keep an empty boundary before it so the
                            # preceding word's authored end survives a save.
                            boundary = f"<{format_timestamp(end_time)}>"
                            parts.extend((boundary, boundary))
                            active_timestamp = end_time
                            has_karaoke_marker = True
                        elif next_start is None:
                            if end_time != float(active_timestamp):
                                parts.append(f"<{format_timestamp(end_time)}>")
                                active_timestamp = end_time
                                has_karaoke_marker = True
                        elif end_time != float(next_start):
                            parts.append(f"<{format_timestamp(end_time)}>")
                            active_timestamp = end_time
                            has_karaoke_marker = True

        if (
            preserve_karaoke_boundaries
            and getattr(line, "end", None) is not None
            and (not segments or segments[-1][0].end != line.end or segments[-1][0].start == line.end)
        ):
            parts.append(f"<{format_timestamp(float(line.end))}>")
            has_karaoke_marker = True

        # Even a single untimed chunk can be explicitly marked as karaoke.
        # Without an angle-bracket marker the loader would treat it as plain text.
        if preserve_karaoke_boundaries and not has_karaoke_marker:
            parts.insert(0, f"<{format_timestamp(line.start)}>")

        serialized_line = prefix + "".join(parts)
        output.append(serialized_line)

    return "\n".join(output) + ("\n" if output else "")


def save_lyrics(path, lines, manual_overrides=None, generation_mode=None, *, offset_ms=0.0) -> None:
    path = Path(path)
    suffix = path.suffix.lower()

    if suffix == ".lrc":
        contents = serialize_lrc(lines, generation_mode=generation_mode)
    elif suffix == ".lrcx":
        contents = serialize_lrcx(
            lines,
            manual_overrides=manual_overrides,
            offset_ms=offset_ms,
            generation_mode=generation_mode,
        )
    elif suffix == ".ttml":
        from lyrics.ttml import serialize_ttml

        if manual_overrides:
            lines = [
                replace(line, segments=_manual_segments(line, manual_overrides))
                if manual_overrides.get(line.text) else line
                for line in lines
            ]
        contents = serialize_ttml(lines, offset_ms=offset_ms)
    else:
        raise ValueError(
            f"Unsupported lyrics format: {path.suffix}. "
            "Use .lrc, .lrcx, or .ttml."
        )

    atomic_write_text(path, contents, backup=True)


def convert_lyrics(
    source_path,
    destination_path,
    manual_overrides=None,
) -> None:
    source_path = Path(source_path)
    destination_path = Path(destination_path)
    lines = load_lyrics(source_path)
    offset_ms = 0.0
    if destination_path.suffix.lower() == ".ttml" and source_path.suffix.lower() in {".lrc", ".lrcx"}:
        offset_ms = get_lrcx_offset(source_path)

    save_lyrics(
        destination_path,
        lines,
        manual_overrides=manual_overrides,
        offset_ms=offset_ms,
    )
