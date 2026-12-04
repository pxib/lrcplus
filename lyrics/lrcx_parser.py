import re
import json
from io import StringIO

from lyrics import native_formats
from lyrics.models import LyricLine, LyricSegment
from lyrics.line_breaks import decode_line_breaks
from lyrics.formatting import _parse_emphasis_python, parse_quote_prefix
from lyrics.parser import get_lrc_generation_mode as get_lrcx_generation_mode
from lyrics.reading_groups import valid_reading_groups


LINE_TIMESTAMP_RE = re.compile(r"\[(\d+):(\d+(?:\.\d+)?)\]")
SEGMENT_TIMESTAMP_RE = re.compile(r"<(\d+):(\d+(?:\.\d+)?)>")
INSTANT_TAG = "<instant>"
RUBY_TOKEN_RE = re.compile(r"\{([^|{}]+)\|([^{}]+)\}")
KARAOKE_TOKEN_RE = re.compile(f"{RUBY_TOKEN_RE.pattern}|{SEGMENT_TIMESTAMP_RE.pattern}")
METADATA_RE = re.compile(r"^\[[A-Za-z][A-Za-z0-9_]*:.*\]$")
OFFSET_RE = re.compile(r"^\[offset:([+-]?\d+(?:\.\d+)?)\]$", re.IGNORECASE)


def get_lrcx_offset(path):
    """Return the LRCX playback offset in milliseconds."""
    try:
        with open(path, "r", encoding="utf-8-sig") as file:
            if native_formats.available():
                metadata = native_formats.read_metadata(file.read())
                if metadata is not None:
                    return metadata[0]
                file.seek(0)
            for raw_line in file:
                match = OFFSET_RE.match(raw_line.strip())
                if match:
                    return float(match.group(1))
    except OSError:
        pass
    return 0.0


def _timestamp(match):
    return int(match.group(1)) * 60 + float(match.group(2))


def parse_mora_reading(reading, start):
    """Return clean ruby text and its cues, with a pair at each pause."""
    result = native_formats.parse_mora(reading, start)
    return _parse_mora_python(reading, start) if result is None else result


def _parse_mora_python(reading, start):
    parts = []
    cues = []
    cursor = offset = 0
    previous = start
    valid = True
    for match in SEGMENT_TIMESTAMP_RE.finditer(reading):
        part = reading[cursor:match.start()]
        parts.append(part)
        offset += len(part)
        timestamp = _timestamp(match)
        if not cues and not part:
            valid = timestamp >= start
        else:
            # Two tags at an interior boundary mark its end and next onset.
            pause = offset > 0 and (len(cues) < 2 or cues[-2][0] != offset)
            valid = valid and (bool(part) or pause) and timestamp > previous
        cues.append((offset, timestamp - start))
        previous = timestamp
        cursor = match.end()
    tail = reading[cursor:]
    parts.append(tail)
    return "".join(parts), tuple(cues) if valid and tail else ()


def _parse_chunk_python(content, start, has_mora):
    empty = not content
    instant = content.startswith(INSTANT_TAG)
    if instant:
        content = content[len(INSTANT_TAG):]
    content = content.replace(r"{\n}", "\n")
    text_parts = []
    ruby_spans = []
    position = 0
    offset = 0

    for match in RUBY_TOKEN_RE.finditer(content):
        literal = content[position:match.start()]
        if literal:
            text_parts.append(literal)
            offset += len(literal)
        base = match.group(1)
        reading = match.group(2)
        text_parts.append(base)
        ruby_spans.append((offset, offset + len(base), reading, None if has_mora else ()))
        offset += len(base)
        position = match.end()

    text_parts.append(content[position:])
    return start, empty, instant, "".join(text_parts), ruby_spans


def _split_chunk(text, ruby_spans, split_newlines):
    """Keep structural newlines separate in explicitly timed karaoke."""
    if not text:
        return
    if not split_newlines or "\n" not in text:
        yield text, ruby_spans
        return

    cursor = 0
    for part in text.splitlines(keepends=True):
        newline = part.endswith("\n")
        visible = part[:-1] if newline else part
        if visible:
            local_spans = []
            for a, b, reading, cues in ruby_spans:
                overlap_a = max(a, cursor)
                overlap_b = min(b, cursor + len(visible))
                if overlap_a < overlap_b:
                    local_spans.append((overlap_a - cursor, overlap_b - cursor, reading, cues))
            yield visible, local_spans
        if newline:
            yield "\n", []
        cursor += len(part)


def load_lrcx(path, *, infer_ends=True):
    with open(path, "r", encoding="utf-8-sig") as file:
        return parse_lrcx(file.read(), infer_ends=infer_ends)


def _scan_lrcx_python(text):
    """Read timed chunks and metadata when the native codec is unavailable."""
    with StringIO(text.lstrip("\ufeff")) as source:
        for raw_line in source:
            line = raw_line.rstrip("\r\n")
            for name in ("line_ends", "reading_groups"):
                prefix = f"[{name}:"
                if line.startswith(prefix) and line.endswith("]"):
                    yield name, line[len(prefix):-1]
                    break
            else:
                if not line or METADATA_RE.match(line):
                    continue
                timestamps = list(LINE_TIMESTAMP_RE.finditer(line))
                if not timestamps:
                    continue
                start = _timestamp(timestamps[0])
                content, quoted = parse_quote_prefix(line[timestamps[-1].end():])
                content, translation_rows = decode_line_breaks(content)
                segment_tags = []
                has_mora = False
                for token in KARAOKE_TOKEN_RE.finditer(content):
                    if token.group(1) is None:
                        segment_tags.append(SEGMENT_TIMESTAMP_RE.match(content, token.start()))
                    elif SEGMENT_TIMESTAMP_RE.search(token.group(2)):
                        has_mora = True
                has_karaoke = bool(segment_tags) or INSTANT_TAG in content or has_mora
                end = (
                    _timestamp(segment_tags[-1])
                    if segment_tags and segment_tags[-1].end() == len(content)
                    else None
                )
                chunks = []
                cursor, time = 0, start
                for tag in segment_tags:
                    chunks.append(_parse_chunk_python(content[cursor:tag.start()], time, has_mora))
                    cursor, time = tag.end(), _timestamp(tag)
                chunks.append(_parse_chunk_python(content[cursor:], time, has_mora))
                yield "line", (start, end, quoted, has_karaoke, translation_rows, chunks)


def parse_lrcx(text, *, infer_ends=True):
    """Load LRCX v1.

    Syntax:
        [mm:ss.xxx]plain text{base|ruby}more text
        [mm:ss.xxx]first chunk<mm:ss.xxx>next chunk

    The line timestamp is the implicit timestamp for the first chunk. Ruby
    annotations can appear anywhere inside a chunk and multiple annotations
    may be adjacent without corrupting the surrounding lyric text.

    Editors use infer_ends=False so a following line's timestamp remains a
    dynamic fallback instead of becoming an authored terminal boundary.
    """
    document = native_formats.parse_document(text, infer_ends)
    if document is not None:
        lines, _, _ = document
        return lines
    return _parse_lrcx_python(text, infer_ends)


def _parse_lrcx_python(text, infer_ends):
    lines = []
    reading_groups = {}
    line_ends = {}
    for kind, record in _scan_lrcx_python(text):
        if kind != "line":
            try:
                value = json.loads(record)
            except (ValueError, TypeError):
                continue
            if isinstance(value, dict):
                if kind == "line_ends":
                    line_ends = value
                else:
                    reading_groups = value
            continue

        line_start, terminal_end, is_blockquote, has_karaoke, translation_lines, chunks = record
        segments = []
        visual_line = 0
        boundary = 0
        boundaries = []
        for timestamp, empty, instant, chunk, ruby_spans in chunks:
            if empty and segments:
                # Consecutive tags can mark a word end and a later line end.
                previous, _ = segments[-1]
                if previous.end is None:
                    previous.end = timestamp
                continue
            for part, annotations in _split_chunk(chunk, ruby_spans, has_karaoke):
                segment = LyricSegment(timestamp, part, instant=instant, visual_line=visual_line)
                segments.append((segment, annotations))
                if part == "\n":
                    visual_line += 1
                boundary += len(part)
                boundaries.append(boundary)

        text = "".join(segment.text for segment, _ in segments)
        text, style_spans, offsets = _parse_emphasis_python(text, boundaries)
        source_offset = 0
        visible_segments = []
        formatting_end = None
        for segment, annotations in segments:
            length = len(segment.text)
            whole_ruby = len(annotations) == 1 and annotations[0][:2] == (0, length)
            source_end = source_offset + length
            start = offsets[source_offset]
            segment.text = text[start:offsets[source_end]]
            for a, b, reading, cues in annotations:
                a, b = offsets[source_offset + a] - start, offsets[source_offset + b] - start
                if a >= b:
                    continue
                if cues is None:
                    reading, cues = _parse_mora_python(reading, segment.start)
                if reading:
                    segment.ruby_spans.append((a, b, reading))
                    if (a, b) == (0, len(segment.text)):
                        segment.mora_cues = cues
            if whole_ruby or segment.mora_cues:
                if len(segment.ruby_spans) == 1 and segment.ruby_spans[0][:2] == (0, len(segment.text)):
                    segment.ruby = segment.ruby_spans[0][2]
                    segment.ruby_source = "manual"
            source_offset = source_end
            if segment.text:
                visible_segments.append(segment)
                formatting_end = None
            elif visible_segments:
                if visible_segments[-1].end is None:
                    visible_segments[-1].end = segment.start
                formatting_end = segment.start
        segments = visible_segments

        # Keep a terminal karaoke boundary separate from the last segment end.
        explicit_end = terminal_end if terminal_end is not None else formatting_end
        if terminal_end is not None and segments and segments[-1].end is None:
            segments[-1].end = terminal_end

        lines.append(
            LyricLine(
                start=line_start,
                text=text,
                segments=segments,
                end=explicit_end,
                has_karaoke=has_karaoke,
                style_spans=style_spans,
                is_blockquote=is_blockquote,
                translation_lines=translation_lines,
            )
        )

    for index, lyric in enumerate(lines):
        end_ms = line_ends.get(str(index))
        if not lyric.has_karaoke and type(end_ms) is int and 0 <= end_ms < 10**15 and end_ms / 1000 >= lyric.start:
            lyric.end = end_ms / 1000
        entries = reading_groups.get(str(index), [])
        candidates = []
        for entry in entries if isinstance(entries, list) else []:
            if (isinstance(entry, list) and len(entry) == 3
                    and type(entry[0]) is int and type(entry[1]) is int
                    and lyric.text[entry[0]:entry[1]] == entry[2]):
                candidates.append(entry[:2])
        lyric.reading_groups = valid_reading_groups(lyric.text, candidates)

    # Keep document/source order intact. A lyric editor may intentionally have
    # unfinished or newly marked timestamps that are out of chronological order.
    # Sorting here changes the user's line priority.
    #
    # Natural karaoke ends still need chronological timing, so compute that
    # relationship through a separate sorted index without moving `lines`.
    timeline = sorted(
        enumerate(lines),
        key=lambda item: (item[1].start, item[0]),
    )
    for timeline_index, (original_index, lyric) in enumerate(timeline):
        if infer_ends and lyric.end is None and timeline_index + 1 < len(timeline):
            lyric.end = timeline[timeline_index + 1][1].start
            lyric.end_inferred = True

    return lines
