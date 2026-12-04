import pytest

from lyrics import native_formats
from lyrics.editor_operations import merge_lyric_lines, split_lyric_line
from lyrics.loader import load_lyrics
from lyrics.lrcx_parser import parse_lrcx, parse_mora_reading
from lyrics.models import LyricLine, LyricSegment
from lyrics.parser import parse_lrc_lines
from lyrics.timing import shift_timing, validate_timing
from lyrics.writer import format_mora_reading, serialize_lrc, serialize_lrcx
from ui.lrc_editor import LrcEditorDialog


RICH_LRCX = (
    "[format:LRCX]\n[version:1]\n"
    '[reading_groups:{"0":[[0,1,"\u97f3"]]}]\n'
    '[line_ends:{"1":7000}]\n'
    "[g:romaji]\n[offset:-125]\n"
    "[00:01.000]> **{\u97f3|\u304a\U0001f3b5<00:01.250><00:01.500>\u3068}**"
    r"<00:02.000><00:02.000>{\nt}<00:03.000><instant>"
    "\U0001f3b5e\u0301{\u63cf|\u3048\u304c} Sound"
    r"{\n}<00:04.000><u>Ending</u><00:04.500><00:05.000>" "\n"
    "[00:06.000]Plain \U0001f3b5\n"
)


@pytest.fixture
def native_operations(monkeypatch):
    if not native_formats.available():
        pytest.skip("Requires the built Rust lyric formats DLL.")
    transform = native_formats._transform
    operations = []

    def track(operation, data):
        output = transform(operation, data)
        operations.append((operation, output is not None))
        return output

    monkeypatch.setattr(native_formats, "_transform", track)
    return operations


def test_lrc_native_sorting_and_writing_match_python(native_operations, monkeypatch):
    source = [
        "[ar:Artist]\n", "[00:03.000][00:01.500]  \u97f3  \r\n",
        "[00:03.000][00:01.500](reading)\n", "[00:02.000]\n",
    ]
    parsed = parse_lrc_lines(iter(source))
    lines = [LyricLine(start, text) for start, text in parsed]
    lines.append(LyricLine(59.99999999999999, "another\nrow"))
    serialized = serialize_lrc(iter(lines), generation_mode="jyut")
    assert parsed == [(1.5, "\u97f3  "), (1.5, "(reading)"), (2.0, ""),
                      (3.0, "\u97f3  "), (3.0, "(reading)")]
    assert native_operations == [(0, True), (16, True)]
    with monkeypatch.context() as python_only:
        python_only.setattr(native_formats, "_api", lambda: None)
        assert parse_lrc_lines(iter(source)) == parsed
        assert serialize_lrc(iter(lines), generation_mode="jyut") == serialized

    assert parse_lrc_lines(["[\uff10\uff10:\uff10\uff11]Unicode timestamp"]) == [
        (1.0, "Unicode timestamp"),
    ]
    assert native_operations[-1] == (0, False)


@pytest.mark.parametrize("infer_ends", [False, True])
def test_lrcx_native_format_matches_python(native_operations, monkeypatch, infer_ends):
    source = "\ufeff" + RICH_LRCX.replace("\n", "\r\n")
    parsed = parse_lrcx(source, infer_ends=infer_ends)
    serialized = serialize_lrcx(parsed, offset_ms=-125, generation_mode="romaji")
    rich, plain = parsed
    assert native_operations == [(8, True), (9, True)]
    assert rich.is_blockquote and rich.translation_lines == [1]
    assert rich.reading_groups == [(0, 1)] and rich.style_spans
    assert rich.segments[0].ruby == "\u304a\U0001f3b5\u3068"
    assert rich.segments[0].mora_cues == ((2, 0.25), (2, 0.5))
    assert rich.segments[0].end == 2.0 and rich.end == 5.0
    translated, = [segment for segment in rich.segments if segment.instant and segment.ruby_spans]
    assert translated.ruby_spans == [(3, 4, "\u3048\u304c")]
    assert plain.end == 7.0 and not plain.end_inferred
    with monkeypatch.context() as python_only:
        python_only.setattr(native_formats, "_api", lambda: None)
        assert parse_lrcx(source, infer_ends=infer_ends) == parsed
        assert serialize_lrcx(parsed, offset_ms=-125, generation_mode="romaji") == serialized
    assert parse_lrcx(serialized, infer_ends=infer_ends) == parsed


def test_editor_mora_field_preserves_pause_and_character_offsets(native_operations, monkeypatch):
    reading = "\u304a\U0001f3b5\u3068"
    tagged = "<00:02.000>\u304a\U0001f3b5<00:02.250><00:02.500>\u3068"
    cues = ((0, 0.0), (2, 0.25), (2, 0.5))
    assert parse_mora_reading(tagged, 2.0) == (reading, cues)
    assert format_mora_reading(reading, 2.0, cues) == tagged
    assert native_operations == [(5, True), (6, True)]
    invalid = tagged.replace("<00:02.500>", "<00:02.250>")
    assert parse_mora_reading(invalid, 2.0) == (reading, ())
    unicode_timestamp = tagged.replace("<00:02.250>", "<\uff10\uff10:\uff10\uff12.250>")
    assert parse_mora_reading(unicode_timestamp, 2.0) == (reading, cues)
    assert native_operations[-1] == (5, False)
    with monkeypatch.context() as python_only:
        python_only.setattr(native_formats, "_api", lambda: None)
        assert parse_mora_reading(tagged, 2.0) == (reading, cues)
        assert format_mora_reading(reading, 2.0, cues) == tagged
        assert parse_mora_reading(invalid, 2.0) == (reading, ())


def test_editor_retains_authored_lrcx_while_editing_a_neighbor(qapp, tmp_path, native_operations):
    path = tmp_path / "rich.lrcx"
    path.write_text(RICH_LRCX, encoding="utf-8")
    original = parse_lrcx(RICH_LRCX, infer_ends=False)
    editor = LrcEditorDialog(path)
    try:
        editor.go_to_lyric_line(1)
        editor.line_text.setPlainText("Edited lyric")
        assert editor.save_document()
    finally:
        editor.done(editor.DialogCode.Rejected)
        editor.deleteLater()

    reopened = LrcEditorDialog(path)
    try:
        assert reopened.lines[0] == original[0]
        assert reopened.lines[1].text == "Edited lyric"
        assert reopened.lines[1].end == original[1].end
        assert reopened.lyrics_offset_ms == -125
        assert "[g:romaji]" in path.read_text(encoding="utf-8")
    finally:
        reopened.done(reopened.DialogCode.Rejected)
        reopened.deleteLater()
    assert all(success for _, success in native_operations)
    assert {8, 9, 10} <= {operation for operation, _ in native_operations}


def test_structural_edits_preserve_the_rust_document_model(native_operations, monkeypatch):
    text = "\u9023\u5e2f\U0001f3b5\u97f3"
    line = LyricLine(
        1, text, end=5, has_karaoke=True, is_blockquote=True,
        segments=[LyricSegment(1, text, end=5, ruby_spans=[(0, 2, "\u308c\u3093\u305f\u3044")])],
        style_spans=[(0, 4, True, False, False, True)], reading_groups=[(0, 2), (2, 4)],
    )

    def edit():
        left, right = split_lyric_line(line, 1)
        shifted = shift_timing([left, right], 250, first=1)
        return left, right, shifted, merge_lyric_lines(shifted, "")

    edited = edit()
    left, right, shifted, merged = edited
    assert native_operations == [(11, True), (13, True), (12, True)]
    assert (left.start, left.end, right.start, shifted[1].start) == (1, 2, 2, 2.25)
    assert (left.segments[0].ruby, right.segments[0].ruby_spans) == (
        "\u308c\u3093", [(0, 1, "\u305f\u3044")],
    )
    assert merged.text == text and merged.is_blockquote and merged.reading_groups == [(2, 4)]
    assert all(segment.needs_timing_review for segment in merged.segments)
    issues = validate_timing([merged], duration_ms=4500)
    assert any("beyond the audio duration" in issue.message for issue in issues)
    assert native_operations[-1] == (18, True)
    with monkeypatch.context() as python_only:
        python_only.setattr(native_formats, "_api", lambda: None)
        assert edit() == edited
        assert validate_timing([merged], duration_ms=4500) == issues


def test_native_load_respects_lrcx_headers_in_older_lrc_files(tmp_path, native_operations):
    path = tmp_path / "old.lrc"
    path.write_text(
        '[format:LRCX]\n[line_ends:{"0":-0,"1":1.0}]\n'
        "[00:00.000]**First**\n[00:00.000]Second\n",
        encoding="utf-8-sig",
    )
    first, second = load_lyrics(path, infer_ends=False)
    assert (first.text, first.end, second.text, second.end) == ("First", 0, "Second", None)
    assert first.style_spans == [(0, 5, True, False, False, False)]
    assert native_operations == [(17, True)]
