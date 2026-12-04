# LRCPlus Slint preview

This Windows prototype plays local music and displays synced lyrics. **Open Music Folder** scans the folder and its subfolders for supported audio. The first track opens paused. Click a track in the queue to play it. The player checks for a same-named `.lrcx` or `.lrc` beside each track.

**Open Playlist** replaces the queue with the playable local tracks from an M3U or M3U8 file in playlist order. **Search queue** filters by file name or path. Launching with no arguments restores the queue and opens the last selected track paused. Slint saves this session in `%LOCALAPPDATA%\LRCPlus\slint-player.json`.

Use **Previous** and **Next** to move through the queue. Playback advances automatically at the end of a track. **Repeat** cycles through Off, Queue, and Track. **Shuffle**, repeat, mute, volume, speed, gapless, and crossfade settings are saved with the session. Moving the volume slider unmutes playback.

For A–B looping, seek to the start and click **Set A**, then seek at least 100 ms later and click **Set B**. This returns playback to A. **Clear A–B** turns the loop off. The loop also clears when the track changes. Gapless playback and crossfade work with supported local tracks at 100% speed. They pause while an A–B loop is active.

The lyric view wraps long lines, keeps furigana attached to its text, and displays timed highlighting, inline emphasis, simultaneous lyrics, and translations. Click a lyric row or drag the seek bar to change the playback position.
An indivisible word or furigana group wider than the lyric pane can still clip.

Build and run the silent demo from the repository root with a current Rust MSVC toolchain. Omit `-- --demo` to restore a saved session.

```powershell
$env:CARGO_TARGET_DIR = "$PWD/build/slint-preview"
cargo run --locked --release --manifest-path native/slint_preview/Cargo.toml -- --demo
```

Pass a folder, playlist, audio file, or lyrics with optional audio on the command line.

```powershell
& "$env:CARGO_TARGET_DIR/release/lrcplus-slint-preview.exe" "song.lrcx" "song.mp3"
& "$env:CARGO_TARGET_DIR/release/lrcplus-slint-preview.exe" "C:/Music"
& "$env:CARGO_TARGET_DIR/release/lrcplus-slint-preview.exe" "C:/Music/queue.m3u8"
```

Audio playback needs the protocol-7 `lrcplus-audio-probe.exe` beside the preview executable. Build the helper into the same target directory with `cargo build --locked --release --manifest-path native/audio_probe/Cargo.toml`. Passing just lyrics runs the silent clock.

The default build uses Slint's software renderer. Add `--no-default-features --features femtovg` to the Cargo command to try the OpenGL renderer. A build made with `--features femtovg` includes both renderers and lets you select one via `SLINT_BACKEND` (`winit-software` or `winit-femtovg`). For comparisons, use the same local audio and lyrics in each app and sample the GUI process separately from the shared audio helper.

