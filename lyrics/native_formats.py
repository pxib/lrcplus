"""Bridge the native LRC codecs to the Python lyric model."""

from ctypes import (
    CDLL, POINTER, Structure, byref, c_bool, c_char_p, c_size_t, c_ubyte, c_void_p, string_at,
)
from functools import lru_cache
from pathlib import Path
from struct import error as StructError, pack, unpack_from
import sys

from lyrics.models import LyricLine, LyricSegment


class _Buffer(Structure):
    _fields_ = [("data", c_void_p), ("size", c_size_t)]


@lru_cache(maxsize=1)
def _api():
    if sys.platform != "win32":
        return None
    if getattr(sys, "frozen", False):
        directory = Path(sys._MEIPASS)
    else:
        directory = Path(__file__).resolve().parents[1] / "build" / "lyric-formats" / "release"
    try:
        library = CDLL(str(directory / "lrcplus_lyric_formats_v1.dll"))
        transform = library.lrcplus_lyrics_transform_v1
        free = library.lrcplus_lyrics_free_v1
    except (OSError, AttributeError):
        return None
    transform.argtypes = (c_ubyte, c_char_p, c_size_t, POINTER(_Buffer))
    transform.restype = c_bool
    free.argtypes = (c_void_p, c_size_t)
    free.restype = None
    return transform, free


def available():
    return _api() is not None


def _transform(operation, data):
    api = _api()
    if api is None:
        return None
    transform, free = api
    output = _Buffer()
    if not transform(operation, data, len(data), byref(output)):
        return None
    try:
        return string_at(output.data, output.size)
    finally:
        free(output.data, output.size)


class _Reader:
    def __init__(self, data):
        self.data = data
        self.offset = 0

    def _number(self, format, size):
        value, = unpack_from(format, self.data, self.offset)
        self.offset += size
        return value

    def flags(self):
        return self._number("<B", 1)

    def count(self):
        return self._number("<I", 4)

    def time(self):
        return self._number("<d", 8)

    def text(self):
        size = self.count()
        start = self.offset
        self.offset += size
        return self.data[start:self.offset].decode("utf-8")

    def cues(self):
        return tuple((self.count(), self.time()) for _ in range(self.count()))

    def optional_time(self):
        return self.time() if self.flags() else None

    def optional_text(self):
        return self.text() if self.flags() else None

    def metadata(self):
        return self.time(), self.optional_text()


def _text(value):
    data = value.encode("utf-8")
    return pack("<I", len(data)) + data


def parse_lrc(lines):
    try:
        payload = pack("<I", len(lines)) + b"".join(_text(line) for line in lines)
    except UnicodeEncodeError:
        return None
    result = _transform(0, payload)
    if result is None:
        return None
    reader = _Reader(result)
    return [(reader.time(), reader.text()) for _ in range(reader.count())]


def _decode_output(data):
    return None if data is None else data.decode("utf-8")


def write_lrc(generation_mode, lines):
    try:
        payload = _optional_text(generation_mode) + pack("<I", len(lines)) + b"".join(
            pack("<d", float(line.start)) + _text(str(line.text)) for line in lines
        )
    except (AttributeError, OverflowError, UnicodeEncodeError):
        return None
    return _decode_output(_transform(16, payload))


def _time(value):
    if type(value) not in (int, float):
        raise TypeError
    return pack("<d", value)


def _optional_time(value):
    return b"\0" if value is None else b"\1" + _time(value)


def _optional_text(value):
    return b"\0" if value is None else b"\1" + _text(value)


def _styles(spans):
    return pack("<I", len(spans)) + b"".join(
        pack("<IIB", a, b, sum(bool(flag) << index for index, flag in enumerate(flags[:4])))
        for a, b, *flags in spans
    )


def _read_styles(reader):
    spans = []
    for _ in range(reader.count()):
        a, b, flags = reader.count(), reader.count(), reader.flags()
        spans.append((a, b, *(bool(flags & (1 << index)) for index in range(4))))
    return spans


def _pack_segment(segment):
    flags = bool(segment.instant) | (bool(segment.needs_timing_review) << 1)
    return (
        _time(segment.start) + _optional_time(segment.end) + pack("<BI", flags, segment.visual_line)
        + _text(segment.text) + _optional_text(segment.ruby) + _optional_text(segment.ruby_source)
        + pack("<I", len(segment.ruby_spans))
        + b"".join(pack("<II", a, b) + _text(reading) for a, b, reading in segment.ruby_spans)
        + _cues(segment.mora_cues)
    )


def _pack_line(line):
    flags = bool(line.has_karaoke) | (bool(line.is_blockquote) << 1) | (bool(line.end_inferred) << 2)
    return (
        _time(line.start) + _optional_time(line.end) + pack("<B", flags) + _text(line.text)
        + _styles(line.style_spans)
        + pack("<I", len(line.translation_lines))
        + b"".join(pack("<I", row) for row in line.translation_lines)
        + pack("<I", len(line.reading_groups))
        + b"".join(pack("<II", *group) for group in line.reading_groups)
        + _pack_lines(line.segments, _pack_segment)
    )


def _pack_lines(lines, encode=_pack_line):
    return pack("<I", len(lines)) + b"".join(encode(line) for line in lines)


def _read_segment(reader):
    start, end, flags = reader.time(), reader.optional_time(), reader.flags()
    visual_line, text = reader.count(), reader.text()
    ruby, source = reader.optional_text(), reader.optional_text()
    spans = [(reader.count(), reader.count(), reader.text()) for _ in range(reader.count())]
    return LyricSegment(
        start, text, end=end, ruby=ruby, ruby_source=source, ruby_spans=spans, mora_cues=reader.cues(),
        visual_line=visual_line, instant=bool(flags & 1), needs_timing_review=bool(flags & 2),
    )


def _read_line(reader):
    start, end, flags, text = reader.time(), reader.optional_time(), reader.flags(), reader.text()
    styles = _read_styles(reader)
    translations = [reader.count() for _ in range(reader.count())]
    groups = [(reader.count(), reader.count()) for _ in range(reader.count())]
    segments = [_read_segment(reader) for _ in range(reader.count())]
    return LyricLine(
        start, text, segments=segments, end=end, end_inferred=bool(flags & 4), has_karaoke=bool(flags & 1),
        is_blockquote=bool(flags & 2), style_spans=styles, translation_lines=translations, reading_groups=groups,
    )


def parse_document(source, infer_ends, *, plain_lrc=False):
    if not available():
        return None
    try:
        data = _transform(17 if plain_lrc else 8, bytes((bool(infer_ends),)) + _text(source))
    except UnicodeEncodeError:
        return None
    if data is None:
        return None
    reader = _Reader(data)
    offset, mode = reader.metadata()
    return [_read_line(reader) for _ in range(reader.count())], offset, mode


def write_document(lines, offset_ms, generation_mode):
    if not available():
        return None
    try:
        data = _time(offset_ms) + _optional_text(generation_mode) + _pack_lines(lines)
    except (AttributeError, OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    return _decode_output(_transform(9, data))


def read_metadata(source):
    if not available():
        return None
    try:
        data = _transform(10, _text(source))
    except UnicodeEncodeError:
        return None
    return None if data is None else _Reader(data).metadata()


def split_line(line, position, fallback_end, readings):
    try:
        data = pack("<I", position) + _optional_time(fallback_end) + pack("<I", len(readings))
        data += b"".join(
            _text(base) + _text(reading) + pack("<II", a, b) + _optional_text(piece)
            for base, reading, a, b, piece in readings
        )
        data += _pack_line(line)
    except (AttributeError, OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    result = _transform(11, data)
    if result is None:
        return None
    reader = _Reader(result)
    return _read_line(reader), _read_line(reader)


def merge_lines(lines, separator):
    if not available():
        return None
    try:
        result = _transform(12, _text(separator) + _pack_lines(lines))
    except (AttributeError, OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    return None if result is None else _read_line(_Reader(result))


def shift_timing(lines, delta_ms, first, last):
    if not available():
        return None
    try:
        result = _transform(13, _time(delta_ms) + pack("<II", first, last) + _pack_lines(lines))
    except (AttributeError, OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    if result is None:
        return None
    reader = _Reader(result)
    return [_read_line(reader) for _ in range(reader.count())]


def validate_timing(lines, duration_ms, offset_ms):
    if not available():
        return None
    try:
        data = _time(offset_ms) + _optional_time(duration_ms) + _pack_lines(lines)
    except (AttributeError, OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    result = _transform(18, data)
    if result is None:
        return None
    reader = _Reader(result)
    return [(reader.count(), reader.text()) for _ in range(reader.count())]


def parse_emphasis(source, boundaries):
    if not available():
        return None
    try:
        data = _text(source) + pack("<I", len(boundaries))
        data += b"".join(pack("<I", boundary) for boundary in boundaries)
    except (OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    result = _transform(14, data)
    if result is None:
        return None
    reader = _Reader(result)
    text = reader.text()
    spans = _read_styles(reader)
    return text, spans, [reader.count() for _ in range(reader.count())]


def format_emphasis(text, spans, offset):
    if not available():
        return None
    try:
        data = _text(text) + pack("<I", offset) + _styles(spans)
    except (AttributeError, OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    return _decode_output(_transform(15, data))


def _cues(cues):
    return pack("<I", len(cues)) + b"".join(pack("<I", offset) + _time(elapsed) for offset, elapsed in cues)


def parse_mora(reading, start):
    if not available() or not isinstance(reading, str):
        return None
    try:
        result = _transform(5, _time(start) + _text(reading))
    except (OverflowError, TypeError, UnicodeEncodeError):
        return None
    if result is None:
        return None
    reader = _Reader(result)
    return reader.text(), reader.cues()


def format_mora(reading, start, cues):
    if not available() or not isinstance(reading, str):
        return None
    try:
        data = _time(start) + _text(reading) + _cues(cues)
    except (OverflowError, TypeError, UnicodeEncodeError, StructError):
        return None
    return _decode_output(_transform(6, data))
