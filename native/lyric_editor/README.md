# LRCPlus Rust player and editor for Windows

## Player

The player uses the egui desktop framework and rfd file dialogs. Its queue
and lyric panels resize independently of the playback controls.

Use **Open** to replace the queue and start playback. Choose several audio
files, open an M3U/M3U8 playlist, or pass paths on the command line. Use
**Add…**, **File → Add Music Folder**, or drag files, playlists, and folders
onto the player to append tracks. **File → Export Queue** saves an M3U8
playlist. The search box filters the Queue, Library, or Favorites view.
Double-click a track or press Enter to play it. The Queue menu can reorder
or remove entries without changing the library.

The Playback menu includes shuffle, repeat queue or track, A–B looping,
speed from 25% to 200%, mute, a three-band equalizer, and a sleep timer.
Gapless playback and crossfade work for supported local tracks at 100% speed.
The library, favorites, queue, and playback preferences are stored in
`%LOCALAPPDATA%\LRCPlus\rust-player.json`. The last selected track opens
paused on restart.

LRCPlus looks for a same-named `.lrcx` file beside the audio, then a `.lrc`
file. Use **Lyrics → Open Lyrics** to choose a different file. The player
follows the file's playback offset, displays simultaneous lines together,
and keeps the active lyric centered. LRCX readings sit above the characters
they annotate and wrap together with those characters. Karaoke follows word
and mora timestamps, including authored pauses. The display also preserves
inline emphasis, blockquotes, and smaller translation rows. Use the Lyrics
menu to toggle readings and translations. Click a lyric to seek to it, or use
**Lyric Delay** to adjust synchronization for the current track.

**Edit Lyrics** pauses playback and opens the lyric editor with the same
audio. For a plain `.lrc` or a track without lyrics, the editor opens an
LRCX draft with a suggested filename beside the song. The player reloads
lyrics after the editor closes. Press F5 to reload changes made elsewhere.

## Editor

The standalone editor uses the Rust LRC/LRCX engine and opens LRCX files.
Select a lyric to edit its text or start time. Changing its start time shifts
its word timings and any authored end by the same amount. The table shows
timings, furigana, and mora cues for the selected lyric.

Use the document bar to start, open, or save an LRCX file. The lyric list
shows timestamps beside the text. The selected line opens in the editing
panel, while a dot marks the line at the playback position.

**Apply** commits the edit to the document. Selecting another line or saving
also applies pending edits. Use **Revert** to discard the current draft or the
**Edit** menu to undo and redo applied edits. **Save As** writes a copy.

- **File** opens an existing LRCX or starts a new one.
- **Lines** adds, duplicates, deletes, and reorders lyrics. Place the cursor in
  the text to split a lyric, or merge it with the following lyric using a space
  or a line break. Merges involving translations use a line break.
- **Edit** finds text and replaces all matches. Search is case-sensitive, and
  **Find Next** wraps to the beginning of the document.
- **Format** toggles bold, italic, strikethrough, underline, and block quotes
  for the selected lyric.
- **Timing** sets the selected lyric's start to the audio playhead, shifts all
  authored timestamps by a signed number of milliseconds, edits the playback
  offset, and checks the document for timing issues.
- Select a karaoke chunk and choose **Edit Word** to edit its start time or
  whole-chunk furigana. Add absolute mora timestamps such as `<00:03.125>`
  inside a reading to time it. Existing partial readings stay in place when
  you edit the chunk's start time.

An LRCX file with an attach tag opens its audio automatically. A relative
attachment path is resolved next to the LRCX file. **Open Audio** selects a
different track for the current session. Use **Play**, the seek bar, or
double-click a lyric to move playback. **Follow playback** keeps the active
line in view while you edit. **Use Playhead** sets the selected lyric's start
to the current playback position.

## Build

Build and launch from the repository root with the Windows MSVC target and
Visual Studio C++ Build Tools. For x64 Windows, use the following commands.

    rustup target add x86_64-pc-windows-msvc
    cargo build --locked --release --target x86_64-pc-windows-msvc --manifest-path native/audio_probe/Cargo.toml --target-dir build/lyric-editor
    cargo build --locked --release --target x86_64-pc-windows-msvc --manifest-path native/lyric_editor/Cargo.toml --target-dir build/lyric-editor
    .\build\lyric-editor\x86_64-pc-windows-msvc\release\lrcplus-player.exe

Keep the player, editor, and audio helper executables in the same folder.
Include `assets/fonts/LICENSE` when distributing the player, which embeds
the repository's Noto Sans JP font.
Pass audio, folder, or playlist paths to `lrcplus-player.exe` or an LRCX path to
`lrcplus-lyric-editor.exe` to open it at startup.
