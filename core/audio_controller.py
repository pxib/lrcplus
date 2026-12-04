import random
import math
from html import escape
from datetime import datetime, timezone
from pathlib import Path

from PySide6.QtCore import QSignalBlocker, Qt, QUrl
from PySide6.QtMultimedia import (
    QAudioBufferOutput,
    QAudioSink,
    QMediaMetaData,
    QMediaPlayer,
)
from PySide6.QtWidgets import QApplication, QMessageBox

from core.recent import add_to_recent_songs
from core.network_stream import parse_stream_url
from core.radio_history import remember_station
from core.background_job import BackgroundJob
from core.audio_sink import dispose_audio_sink
from core.settings import save_playback_settings
from core.playlists import path_key
from core.favorites import favorite_key
from core.weighted_shuffle import track_weight
from core.replaygain import ReplayGain, read_replaygain
from core.audio_dsp import (
    volume_to_gain,
    snap_volume_percentage,
    apply_pcm_gain,
    apply_pcm_gain_to_bytes,
    PcmRateProcessor,
    apply_pcm_pitch_to_bytes,
    reset_pcm_pitch_state,
    flush_pcm_pitch_state,
)



class AudioController:
        _stream_url = None
        _stream_error = False
        _live_speed_locked = False
        _live_rate_session = False
        _live_playback_delayed = False
        _station = None
        _station_history_pending = False

        def _replaygain_options(self):
            settings = getattr(self, "playback_settings", {})
            return (settings.get("replaygain_mode", "off"),
                    settings.get("replaygain_preamp", 0),
                    settings.get("replaygain_prevent_clipping", True))

        def _handle_gapless_fallback(self, error):
            self._load_replaygain()
            self.statusBar().showMessage(f"Gapless playback unavailable: {error}", 7000)

        def _handle_rust_playback_fallback(self, error):
            self._configure_pcm_volume(self.volume_slider.value())
            if error:
                self.statusBar().showMessage(f"Rust playback unavailable: {error}", 7000)

        def _replaygain_multiplier(self):
            return getattr(self, "_replaygain_tags", ReplayGain()).multiplier(*self._replaygain_options())

        def _load_replaygain(self, *, refresh=False):
            job = getattr(self, "_replaygain_job", None)
            if job is not None:
                job.cancel()
            if not refresh:
                self._replaygain_tags = getattr(self.media_player, "rust_preloaded_tags", None) or ReplayGain()
                self._configure_pcm_volume(self.volume_slider.value())
            path = getattr(self, "current_audio_path", None)
            if (path is None or self._replaygain_options()[0] == "off"
                    or (not refresh and getattr(self.media_player, "_gapless_active", False))):
                return
            if job is None:
                job = self._replaygain_job = BackgroundJob(self, "replaygain-tags")
                job.finished.connect(self._apply_replaygain)
            job.start(lambda: (path, read_replaygain(path)))

        def _apply_replaygain(self, result):
            path, tags = result
            if path == self.current_audio_path:
                if getattr(self.media_player, "_gapless_active", False):
                    decoder = self.media_player._decoder
                    if decoder is not None and path_key(decoder.path) == path_key(path):
                        decoder.tags = tags
                self._replaygain_tags = tags
                self._configure_pcm_volume(self.volume_slider.value())

        def _invalidate_gapless_preload(self, *, refresh=False):
            self._gapless_shuffle_choice = None
            invalidate = getattr(self.media_player, "invalidate_preload", None)
            if invalidate is not None:
                invalidate(refresh=refresh)

        def _gapless_next_path(self):
            if getattr(self, "_repeat_remaining", None) is not None:
                return None
            if getattr(self, "_ab_start", None) is not None:
                return None
            timer = getattr(self, "sleep_timer", None)
            if timer is not None:
                timer.check()
                if timer.finishing or getattr(self, "_sleep_expired", False):
                    return None
            after = self.playback_settings.get("after_playback", "next_track")
            if after == "repeat_track":
                return str(self.current_audio_path) if self.current_audio_path else None
            paths = self._playback_paths()
            if not paths:
                return None
            current = self._active_index(paths)
            priority = getattr(self, "_priority_queue_indices", [])
            if self.playback_settings.get("play_mode", "library") == "playlist" and priority:
                return str(paths[priority[0]])
            if getattr(self, "shuffle_enabled", False) and len(paths) > 1:
                forward = getattr(self, "_shuffle_forward_history", [])
                for entry in reversed(forward):
                    target = self._resolve_history_index(entry, paths)
                    if target is not None:
                        return str(paths[target])
                target = self._choose_shuffle_index(paths, current)
                self._gapless_shuffle_choice = (tuple(map(str, paths)), current, target)
                return str(paths[target])
            if current + 1 < len(paths):
                return str(paths[current + 1])
            return str(paths[0]) if after == "repeat_all" else None

        def load_audio(self, path):
            """Load a track; False means a sleep timer suppressed its autoplay."""
            if hasattr(self, "_clear_counted_repeat"):
                self._clear_counted_repeat()
            if hasattr(self, "_suspend_ab_loop"):
                self._suspend_ab_loop()
            audio_path = Path(path).expanduser().resolve()
            allow_autoplay = self._sleep_before_track_load() if hasattr(self, "sleep_timer") else True
            if hasattr(self, "statistics"):
                self._statistics_checkpoint()

            handoff = getattr(self.media_player, "_gapless_handoff", False)
            if not handoff:
                self._live_rate_session = False
                self._flush_pcm_output()
                self.media_player.stop()

            self.current_audio_path = audio_path
            if self._stream_url is not None:
                self._stream_lyrics.reset()
                self._set_live_playback_delayed(False)
                self._stream_url = None
                self._stream_error = False
                self._set_live_speed_lock(False)
                self._station = None
                self._station_history_pending = False
                self.statusBar().clearMessage()
                self._show_network_source("")
                self._sync_waveform_visibility()
                self.seek_slider.setEnabled(True)
                self._set_live_transport(False)
            if hasattr(self, "_refresh_repeat"):
                self._refresh_repeat()

            self._clear_track_lyrics()

            if getattr(self, "plugin_manager", None) is not None:
                self.plugin_manager.emit("track_changed", path=str(audio_path))

            # A missed sliderReleased event can leave the old boolean stuck True,
            # which previously froze seekbar updates until another media load.
            # Reset both the legacy flag and the actual slider interaction state.
            self.is_seeking = False
            if hasattr(self, "seek_slider"):
                self.seek_slider.setSliderDown(False)

            # Update the lyrics background immediately when the track changes.
            # This currently uses embedded artwork; future sources (album
            # lookup/booru) can feed the same background widget.
            if hasattr(self, "update_background_for_audio"):
                self.update_background_for_audio(audio_path)

            # Local (File) lyric settings are resolved whenever the track changes.
            self.refresh_lyrics_settings_for_current_file()

            current = self.current_index
            if not (0 <= current < len(self.playlist)
                    and path_key(self.playlist[current]) == path_key(audio_path)):
                self.current_index = next((i for i, entry in enumerate(self.playlist)
                                           if path_key(entry) == path_key(audio_path)), -1)
                if self.current_index < 0 and self.playback_settings.get("play_mode", "library") == "playlist":
                    self.playlist.append(audio_path)
                    self.current_index = len(self.playlist) - 1
            if self.playback_settings.get("play_mode", "library") == "playlist":
                self._priority_queue_indices = [i for i in getattr(self, "_priority_queue_indices", [])
                                                if i != self.current_index]

            self.current_line = -1
            self.last_lyric_text = None

            self.lyric_widget.set_lyric("")

            # Reset the seek UI before the new media reports its duration.
            self.seek_slider.setRange(0, 0)
            self.seek_slider.setValue(0)
            self.current_time_label.setText("0:00")
            self.duration_label.setText("0:00")
            if hasattr(self, "waveform_widget"):
                self.waveform_widget.set_position(0)
                self.waveform_widget.set_duration(0)
                self.waveform_widget.set_lyric_times([])
                self.waveform_widget.load_audio(audio_path)

            if not handoff:
                self._flush_pcm_output()
            self._replaygain_tags = ReplayGain()
            self._configure_pcm_volume(self.volume_slider.value())

            # Load audio.
            self.media_player.setSource(
                QUrl.fromLocalFile(
                    str(audio_path)
                )
            )
            if hasattr(self, "_restore_ab_loop"):
                self._restore_ab_loop(audio_path)
            self._set_native_pitch_compensation()
            if hasattr(self, "statistics"):
                self._statistics_track_started()
            self._load_replaygain()

            # Folder walks and lyric-file reads must not delay playback or PCM
            # callbacks on the GUI thread. Only apply the current search result.
            self._start_lyrics_search(audio_path)
            add_to_recent_songs(audio_path)

            # Update UI.
            self.setWindowTitle(
                f"LRCPlus — {audio_path.name}"
            )

            if hasattr(self, "_notify_queue_changed"):
                self._notify_queue_changed()
            else:
                self.update_transport_buttons()
            return allow_autoplay


        def play_radio_station(self, station):
            self.load_stream(station.url, station=station)


        def load_stream(self, text, *, station=None):
            url = parse_stream_url(text)

            allow_autoplay = self._sleep_before_track_load()
            self._statistics_checkpoint()
            self._clear_counted_repeat()
            self._suspend_ab_loop()
            self._flush_pcm_output()
            self.media_player.stop()
            self.current_audio_path = None
            self.current_index = -1
            self._stream_url = url
            self._stream_error = False
            self._station = station
            self._station_history_pending = False
            self._clear_track_lyrics()
            self.current_line = -1
            self.last_lyric_text = None
            self.lyric_widget.set_lyric("")
            self._invalidate_booru_request()
            self.lyrics_background.clear_artwork()
            self.refresh_lyrics_settings_for_current_file()
            self._refresh_repeat()
            self._refresh_ab_loop()
            self.is_seeking = False
            self.seek_slider.setSliderDown(False)
            self.waveform_widget.load_audio(None)
            self.waveform_widget.set_lyric_times([])
            self._sync_waveform_visibility()
            name = station.name if station else url.host()
            self.setWindowTitle(f"LRCPlus — {name}")
            self._show_network_source(name)
            self.duration_changed(0)
            self._update_stream_seekability()
            self._load_replaygain()
            if self.plugin_manager is not None:
                self.plugin_manager.emit("stream_changed")
            self._notify_queue_changed()
            self._open_stream_source(autoplay=allow_autoplay)


        def _show_network_source(self, name):
            self.network_source_label.setText(name)
            self.network_source_label.setToolTip(f"<qt>{escape(name)}</qt>" if name else "")


        def _open_stream_source(self, *, autoplay=True, resume=False):
            self._set_live_playback_delayed(False)
            self._stream_lyrics.reset()
            self._stream_error = False
            if self.media_player.source() == self._stream_url:
                self.media_player.setSource(QUrl())
            self._set_live_speed_lock(True)
            self.statusBar().showMessage(f"Connecting to {self._stream_url.host()}…")
            configure_network = getattr(self.media_player, "configure_rust_network", None)
            if configure_network is not None:
                configure_network(self._station is not None)
            self.media_player.setSource(self._stream_url)
            if resume:
                self._statistics_rebase()
            else:
                self._statistics_track_started()
                self._station_history_pending = self._station is not None
            self._set_native_pitch_compensation()
            if autoplay and not self._stream_error:
                self.media_player.play()


        def _prepare_playback_resume(self):
            if not self._is_live_stream():
                return True
            if not self.playback_settings.get("resume_live_from_buffer"):
                return self._rejoin_live_stream(autoplay=False)
            self._set_live_playback_delayed(True)
            self._apply_radio_lyrics_preference()
            self._update_stream_seekability()
            return True


        def _rejoin_live_stream(self, *, autoplay=True):
            if self._is_live_stream():
                self._flush_pcm_output()
                self._open_stream_source(autoplay=autoplay, resume=True)
            return not self._stream_error


        def _set_live_playback_delayed(self, delayed):
            self._live_playback_delayed = delayed
            self.go_live_button.setVisible(delayed)


        def _record_station_history(self, position_ms):
            if (not self._station_history_pending or position_ms <= 0 or self._stream_error
                    or not self.media_player.isPlaying() or self.media_player.source() != self._stream_url):
                return
            self._station_history_pending = False
            try:
                remember_station(self._station)
            except OSError:
                self.statusBar().showMessage("Could not save station history.", 5000)
            else:
                self.station_history_changed.emit()


        def _handle_stream_error(self, error, _detail):
            if (self._stream_url is None or self.media_player.source() != self._stream_url
                    or getattr(self, "_closing", False)):
                return
            self._stream_error = True
            self._set_live_playback_delayed(False)
            self._stream_lyrics.reset()
            self._flush_pcm_output()
            self._update_stream_seekability()
            reason = {
                QMediaPlayer.Error.FormatError: "Unsupported audio format",
                QMediaPlayer.Error.AccessDeniedError: "Access denied",
                QMediaPlayer.Error.NetworkError: "Network error",
            }.get(error, "Could not open the audio stream")
            self.statusBar().showMessage(f"{reason} ({self._stream_url.host()}). Press Play to retry.")


        def _clear_track_lyrics(self):
            self._cancel_lyrics_search()
            credit_label = getattr(self, "lyrics_credit_label", None)
            if credit_label is not None:
                credit_label.hide()
            self.lyric_lines = []
            self.lyrics = []
            self.lyric_times = []
            self._playback_line_indices = []
            self.current_lyrics_path = None
            self.plain_lyrics_mode = False
            self._furigana_prefetch_id = getattr(self, "_furigana_prefetch_id", 0) + 1
            self.scrolling_lyrics_widget.clear()
            self.lyrics_list_widget.clear()
            self.furigana_progress_bar.hide()


        def _cancel_lyrics_search(self):
            job = getattr(self, "_lyrics_search_job", None)
            if job is not None:
                job.cancel()

        def _start_lyrics_search(self, audio_path):
            if getattr(self, "_lyrics_search_job", None) is None:
                self._lyrics_search_job = BackgroundJob(self, "lyrics-search")
                self._lyrics_search_job.finished.connect(self._apply_lyrics_search_result)
                self._lyrics_search_job.failed.connect(
                    lambda error: self.statusBar().showMessage(f"Lyrics search failed: {error}", 5000)
                )

            def search():
                path = self.find_lrc_for_audio(audio_path)
                return audio_path, path if path.is_file() else None

            self._lyrics_search_job.start(search)

        def _apply_lyrics_search_result(self, result):
            audio_path, lrc_path = result
            if audio_path != self.current_audio_path or lrc_path is None:
                return
            self.load_lrc_file(str(lrc_path))
            self.update_lyrics(self.media_player.position())
            add_to_recent_songs(audio_path, lrc_path)

        def toggle_playback(self):
            if not self.current_audio_path and self._stream_url is None:
                paths = self._playback_paths()
                if paths:
                    index = self._choose_shuffle_index(paths, -1) if self.shuffle_enabled else 0
                    self._load_playback_index(paths, index)
                return

            if self._stream_url is not None and (
                self._stream_error or self.media_player.source() != self._stream_url
            ):
                self._open_stream_source()
            elif self.media_player.playbackState() == QMediaPlayer.PlaybackState.PlayingState:
                self.media_player.pause()
            else:
                self.media_player.play()


        def stop_playback(self):
            if hasattr(self, "_clear_counted_repeat"):
                self._clear_counted_repeat()
            if hasattr(self, "statistics"):
                self._statistics_checkpoint()
            timer = getattr(self, "sleep_timer", None)
            if timer is not None:
                timer.cancel()
            self._flush_pcm_output()
            if self._stream_url is not None:
                self._set_live_playback_delayed(False)
                self._stream_lyrics.reset()
                self.media_player.setSource(QUrl())
                self.statusBar().clearMessage()
            else:
                self.media_player.stop()
            if self._live_rate_session:
                self._live_rate_session = False
                self._configure_pcm_volume(self.volume_slider.value())
            if hasattr(self, "statistics"):
                self._statistics_track_started()
            self.current_line = -1
            self.last_lyric_text = None
            self.seek_slider.setValue(0)
            self.current_time_label.setText("0:00")
            self.lyric_widget.set_lyric("")
            self.scrolling_lyrics_widget.set_current_line(-1, animate=False)


        def skip_seconds(self, seconds):
            duration = self.media_player.duration()
            if duration <= 0 or not self._can_seek_source():
                return
            new_position = max(0, min(duration, self.media_player.position() + int(seconds * 1000)))
            self._flush_pcm_output()
            self.media_player.setPosition(new_position)


        def _playback_paths(self):
            if getattr(self, "playback_settings", {}).get("play_mode", "library") == "library":
                return [Path(track.path) for track in getattr(self, "library_tracks", [])]
            return list(getattr(self, "playlist", []))


        def set_playback_source(self, source):
            if source not in {"library", "playlist"}:
                return
            if self.playback_settings.get("play_mode", "library") != source:
                self._clear_shuffle_history()
            self.playback_settings["play_mode"] = source
            self._invalidate_gapless_preload()
            save_playback_settings(self.playback_settings)
            self._update_playback_source_control()
            self.update_transport_buttons()


        def _update_playback_source_control(self):
            combo = getattr(self, "playback_source_combo", None)
            if combo is not None:
                with QSignalBlocker(combo):
                    combo.setCurrentIndex(combo.findData(self.playback_settings.get("play_mode", "library")))


        def _active_index(self, paths):
            if not paths or not getattr(self, "current_audio_path", None):
                return -1
            try:
                index = getattr(self, "current_index", -1)
                if (getattr(self, "playback_settings", {}).get("play_mode", "library") == "playlist"
                        and 0 <= index < len(paths)
                        and path_key(paths[index]) == path_key(self.current_audio_path)):
                    return index
                current = str(Path(self.current_audio_path).resolve())
                return next(i for i, path in enumerate(paths) if path_key(path) == path_key(current))
            except (OSError, StopIteration):
                return -1


        def _album_key(self, path, album_lookup=None):
            target = str(Path(path).resolve())
            if album_lookup is None:
                album_lookup = {
                    str(Path(track.path).resolve()): (
                        track.album_artist or track.artist or "",
                        track.album or Path(track.path).parent.name,
                    )
                    for track in getattr(self, "library_tracks", [])
                }
            return album_lookup.get(target, ("", Path(path).parent.name))


        def _choose_shuffle_index(self, paths, current, direction=1):
            reserved = getattr(self, "_gapless_shuffle_choice", None)
            if direction == 1 and reserved is not None:
                self._gapless_shuffle_choice = None
                if reserved[0] == tuple(map(str, paths)) and reserved[1] == current:
                    return reserved[2]
            if len(paths) <= 1:
                return current if current >= 0 else 0
            mode = getattr(self, "playback_settings", {}).get("shuffle_mode", "tracks")
            if mode == "albums":
                album_lookup = {
                    str(Path(track.path).resolve()): (
                        track.album_artist or track.artist or "",
                        track.album or Path(track.path).parent.name,
                    )
                    for track in getattr(self, "library_tracks", [])
                }
                keys = [self._album_key(path, album_lookup) for path in paths]
                current_key = keys[current] if current >= 0 else None
                groups = {}
                for i, key in enumerate(keys):
                    groups.setdefault(key, []).append(i)
                candidates = [key for key in groups if key != current_key] or list(groups)
                chosen = random.choice(candidates)
                return groups[chosen][-1 if direction < 0 else 0]
            candidates = [i for i in range(len(paths)) if i != current]
            if mode == "weighted":
                history_getter = getattr(self, "_weighted_shuffle_history", None)
                history = history_getter() if history_getter else {}
                settings = self.playback_settings
                favorites = getattr(self, "favorite_paths", set())
                now = datetime.now(timezone.utc)
                weights = [track_weight(
                    favorite=favorite_key(paths[i]) in favorites,
                    last_played=history.get(path_key(paths[i])),
                    prefer_favorites=settings.get("shuffle_prefer_favorites", True),
                    prefer_older=settings.get("shuffle_prefer_older", True), now=now,
                ) for i in candidates]
                return random.choices(candidates, weights=weights, k=1)[0]
            return random.choice(candidates)


        def _load_playback_index(self, paths, index):
            if not 0 <= index < len(paths):
                return False
            if getattr(self, "playback_settings", {}).get("play_mode", "library") == "playlist":
                self.current_index = index
                self._priority_queue_indices = [i for i in getattr(self, "_priority_queue_indices", []) if i != index]
            if self.load_audio(str(paths[index])) is not False:
                self.media_player.play()
            return True


        def _clear_shuffle_history(self):
            self._shuffle_history = []
            self._shuffle_forward_history = []


        def _resolve_history_index(self, entry, paths):
            index, key = entry
            if 0 <= index < len(paths) and path_key(paths[index]) == key:
                return index
            return next((i for i, path in enumerate(paths) if path_key(path) == key), None)


        def previous_track(self):
            if self._stream_url is not None:
                return
            paths = self._playback_paths()
            if not paths:
                return
            if self.media_player.position() > 3000:
                self._flush_pcm_output()
                self.media_player.setPosition(0)
                return
            current = self._active_index(paths)
            if current < 0:
                return
            if getattr(self, "shuffle_enabled", False):
                history = getattr(self, "_shuffle_history", [])
                while history:
                    target = self._resolve_history_index(history.pop(), paths)
                    if target is not None:
                        self._shuffle_forward_history.append(
                            (current, path_key(paths[current]))
                        )
                        self._load_playback_index(paths, target)
                        return
                target = self._choose_shuffle_index(paths, current, -1)
            else:
                target = current - 1
                if target < 0:
                    self._flush_pcm_output()
                    self.media_player.setPosition(0)
                    return
            self._load_playback_index(paths, target)


        def next_track(self):
            paths = self._playback_paths()
            if not paths:
                return
            current = self._active_index(paths)
            if current < 0:
                current = -1
            priority = getattr(self, "_priority_queue_indices", [])
            if (getattr(self, "playback_settings", {}).get("play_mode", "library") == "playlist"
                    and priority):
                target = priority.pop(0)
                if getattr(self, "shuffle_enabled", False):
                    if current >= 0:
                        self._shuffle_history.append((current, path_key(paths[current])))
                    self._shuffle_forward_history.clear()
            elif getattr(self, "shuffle_enabled", False):
                forward_history = getattr(self, "_shuffle_forward_history", [])
                while forward_history:
                    target = self._resolve_history_index(forward_history.pop(), paths)
                    if target is not None:
                        if current >= 0:
                            self._shuffle_history.append(
                                (current, path_key(paths[current]))
                            )
                        self._load_playback_index(paths, target)
                        return
                if current >= 0:
                    self._shuffle_history.append((current, path_key(paths[current])))
                target = self._choose_shuffle_index(paths, current, 1)
            else:
                target = current + 1
                if target >= len(paths):
                    self.stop_playback()
                    return
            self._load_playback_index(paths, target)


        def update_transport_buttons(self):
            has_track = self.current_audio_path is not None
            for button in (self.previous_button, self.rewind_button, self.play_button, self.stop_button, self.forward_button):
                button.setEnabled(has_track)
            paths = self._playback_paths()
            if self._stream_url is not None:
                self.stop_button.setEnabled(True)
                self.play_button.setEnabled(True)
                self._update_stream_seekability()
            else:
                self.play_button.setEnabled(has_track or bool(paths))
            current = self._active_index(paths)
            priority = (getattr(self, "playback_settings", {}).get("play_mode", "library") == "playlist"
                        and bool(getattr(self, "_priority_queue_indices", [])))
            can_next = has_track and (priority or self.shuffle_enabled and len(paths) > 1 or current + 1 < len(paths))
            self.next_button.setEnabled(can_next)


        def _can_seek_source(self):
            return self._stream_url is None or (
                not self._stream_error and self.media_player.source() == self._stream_url
                and self.media_player.isSeekable()
                and self.media_player.duration() > 0
            )


        def _update_stream_seekability(self):
            if self._stream_url is not None:
                if not getattr(self, "_closing", False):
                    self._set_live_speed_lock(
                        self.media_player.source() != self._stream_url
                        or self.media_player.duration() <= 0
                    )
                enabled = self._can_seek_source()
                for control in (self.seek_slider, self.rewind_button, self.forward_button):
                    control.setEnabled(enabled)
                live = self._is_live_stream()
                self._set_live_transport(live)
                if live:
                    self.duration_label.setText("Delayed" if self._live_playback_delayed else "Live")
                else:
                    self.duration_label.setText(self.format_time(self.media_player.duration()))


        def _is_live_stream(self):
            return (self._stream_url is not None and not self._stream_error
                    and self.media_player.source() == self._stream_url
                    and self.media_player.duration() <= 0)


        def _set_live_transport(self, live):
            self.seek_slider.set_live(live)
            self.current_time_label.set_clickable(not live)
            self._update_time_display_tooltip(live)


        def cycle_shuffle_mode(self):
            self.shuffle_enabled = not self.shuffle_enabled
            self._clear_shuffle_history()
            self._invalidate_gapless_preload()
            self.playback_settings["shuffle_enabled"] = self.shuffle_enabled
            save_playback_settings(self.playback_settings)
            self._update_shuffle_button_text()
            self.update_transport_buttons()


        def _update_shuffle_button_text(self):
            if not hasattr(self, "shuffle_button"):
                return
            if not getattr(self, "shuffle_enabled", False):
                self.shuffle_button.setText("Shuffle: Off")
                return
            mode = getattr(self, "playback_settings", {}).get("shuffle_mode", "tracks")
            self.shuffle_button.setText(f"Shuffle: {'Weighted' if mode == 'weighted' else mode.title()}")
            refresh = getattr(self, "_refresh_shuffle_history", None)
            if refresh is not None:
                refresh()


        def start_seeking(self):
            self.is_seeking = True


        def finish_seeking(self):
            try:
                if not self._can_seek_source():
                    return
                self._flush_pcm_output()
                self.media_player.setPosition(
                    self.seek_slider.value()
                )
            finally:
                # Never leave seekbar updates permanently disabled.
                self.is_seeking = False


        def _activate_pcm_route(self):
            self._pcm_route_active = True
            self.audio_output.setVolume(0.0)
            lyric_timer = getattr(self, "_processed_lyric_timer", None)
            if lyric_timer is not None:
                lyric_timer.start()
                self._update_processed_lyric_position()


        def _stop_pcm_sink(self):
            worker = getattr(self, "_pcm_worker", None)
            if getattr(worker, "owns_output", False):
                worker.reset()
            self._pcm_drain_timer.stop()
            self._pcm_pending.clear()
            self._pcm_route_active = False
            lyric_timer = getattr(self, "_processed_lyric_timer", None)
            if lyric_timer is not None:
                lyric_timer.stop()
                self._last_processed_lyric_ms = None
            sink = getattr(self, "_pcm_sink", None)
            if sink is not None:
                dispose_audio_sink(sink)
            self._pcm_sink = None
            self._pcm_sink_io = None


        def _flush_pcm_output(self):
            if hasattr(self, "statistics"):
                self._statistics_sample()
            self._pcm_end_pending = False
            self._stop_pcm_sink()
            rate_processor = getattr(self, "_pcm_rate_processor", None)
            if rate_processor is not None:
                rate_processor.reset()
            self._pcm_rate_format = None
            worker = getattr(self, "_pcm_worker", None)
            if worker is None:
                reset_pcm_pitch_state()
            elif not getattr(worker, "owns_output", False):
                worker.reset()
            if hasattr(self, "volume_slider"):
                self.audio_output.setVolume(min(1.0, getattr(
                    self, "_current_pcm_gain", self.volume_slider.value() / 100.0)))


        def _pcm_pitch_shift(self):
            """Return the pitch adjustment after rate resampling the PCM stream."""
            if self._pitch_follows_speed():
                # Linked mode uses speed for pitch and disables the manual offset.
                return 0.0
            pitch = float(getattr(self, "pitch_semitones", 0.0))
            speed = max(0.01, float(getattr(self, "playback_speed", 1.0)))
            speed_pitch = 12.0 * math.log2(speed)
            # Cancel the resampling pitch change, then apply the chosen pitch.
            return pitch - speed_pitch


        def _displayed_pitch_semitones(self):
            """Return the audible pitch shift represented by the current controls."""
            pitch = float(getattr(self, "pitch_semitones", 0.0))
            if not self._pitch_follows_speed():
                return pitch
            speed = max(0.01, float(getattr(self, "playback_speed", 1.0)))
            return 12.0 * math.log2(speed)


        def _pcm_rate_active(self):
            return abs(float(getattr(self, "playback_speed", 1.0)) - 1.0) >= 0.001


        def _pcm_equalizer_active(self):
            equalizer = getattr(self, "_equalizer", None)
            return equalizer is not None and equalizer.configuration is not None

        def audio_signal_path(self):
            """Read the current route without changing playback or reserving a successor."""
            player = self.media_player
            source = player.source()
            device = self.audio_output.device()
            output_available = not device.isNull() and not getattr(self, "_audio_output_unavailable", False)
            has_audio = not source.isEmpty()
            gapless = player._gapless_active
            rust = getattr(player, "rust_active", False)
            processed = getattr(self, "_pcm_route_active", False)
            sample_rate = 0
            effects = []
            route = "No audio loaded"
            if has_audio and output_available:
                if rust:
                    decoder = "Symphonia" if source.isLocalFile() else "FFmpeg"
                    route = f"Rust ({decoder} and WASAPI)"
                    sample_rate = player.rust_output_sample_rate
                elif gapless:
                    route = "FFmpeg → PCM output"
                    sample_rate = player.gapless_output_sample_rate()
                elif processed:
                    route = "Qt Multimedia → Processed PCM output"
                    worker = getattr(self, "_pcm_worker", None)
                    sink = getattr(self, "_pcm_sink", None)
                    if getattr(worker, "owns_output", False):
                        sample_rate = worker.output_sample_rate()
                    elif sink is not None:
                        sample_rate = sink.format().sampleRate()
                else:
                    route = "Qt Multimedia → Direct output"
                if (rust or gapless or processed) and self._pcm_equalizer_active():
                    effects.append("Equalizer")
                if self._pcm_rate_active():
                    effects.append(f"Speed {self.playback_speed:.0%}")
                    if rust and not self._pitch_follows_speed():
                        effects.append("Independent pitch")
                pitch = self._displayed_pitch_semitones()
                if abs(pitch) >= 0.001:
                    if rust or processed or self._pitch_follows_speed():
                        effects.append(f"Pitch {pitch:+.2f} semitones")
                    elif not gapless:
                        effects.append("Independent pitch requires processed output")
            elif has_audio:
                route = "No output device available"

            mode, preamp, prevent_clipping = self._replaygain_options()
            replaygain = "Off"
            if mode != "off" and not source.isLocalFile():
                replaygain = "Available for local files only" if has_audio else "No audio loaded"
            elif mode != "off":
                tags = player.gapless_replaygain() or getattr(self, "_replaygain_tags", ReplayGain())
                album = mode == "album" and tags.album_gain is not None
                if album or tags.track_gain is not None:
                    gain = tags.multiplier(mode, preamp, prevent_clipping)
                    label = "Album" if album else "Track"
                    if mode == "album" and not album:
                        label += " (album gain unavailable)"
                    replaygain = f"{label}, {20 * math.log10(gain):+.1f} dB"
                else:
                    replaygain = "No gain data for this track"

            codec = ""
            if has_audio and not gapless:
                key = QMediaMetaData.Key.AudioCodec
                tracks = player.audioTracks()
                active = player.activeAudioTrack()
                if 0 <= active < len(tracks):
                    codec = tracks[active].stringValue(key)
                codec = codec or player.metaData().stringValue(key)
            gapless_status, crossfade_status = player.transition_status()
            return source, {
                "Codec": codec,
                "Playback route": route,
                "Audio output": (device.description() or "Unnamed output") if output_available else "Unavailable",
                "Output sample rate": f"{sample_rate:,} Hz" if sample_rate else "Unavailable",
                "Rust underrun frames": f"{player.rust_underrun_frames:,}" if rust else "",
                "ReplayGain": replaygain,
                "DSP": ", ".join(effects) or ("Bypassed" if has_audio and output_available else "Unavailable"),
                "Gapless": gapless_status,
                "Crossfade": crossfade_status,
            }


        def _refresh_equalizer_route(self):
            if not getattr(self, "_closing", False):
                self._configure_pcm_volume(self.volume_slider.value())


        def _configure_pcm_volume(self, value, refresh_format=False):
            value = int(value)
            decoder = getattr(self.media_player, "_decoder", None)
            if getattr(self.media_player, "_gapless_active", False) and decoder is not None:
                self._replaygain_tags = decoder.tags
            volume = volume_to_gain(value)
            normalization = self._replaygain_multiplier()
            self._current_pcm_gain = volume * normalization
            pitch_active = abs(self._pcm_pitch_shift()) >= 0.001
            rate_active = self._pcm_rate_active()
            live_speed = self._live_rate_session
            gapless = self.playback_settings.get("gapless_playback", False)
            crossfade = self.playback_settings.get("crossfade_seconds", 0)
            rg_options = self._replaygain_options()
            configure_gapless = getattr(self.media_player, "configure_gapless", None)
            gapless_active = configure_gapless is not None and configure_gapless(
                gapless,
                volume, rg_options,
                compatible=not (pitch_active or rate_active or live_speed),
                crossfade_seconds=crossfade,
            )
            configure_rust = getattr(self.media_player, "configure_rust", None)
            equalizer = getattr(getattr(self, "_equalizer", None), "configuration", None)
            rust_active = configure_rust is not None and configure_rust(
                0.0 if self.audio_output.isMuted() else volume,
                compatible=not getattr(self, "_audio_output_unavailable", False),
                pitch_linked=self._pitch_follows_speed(),
                semitones=getattr(self, "pitch_semitones", 0.0),
                gapless=gapless,
                crossfade=crossfade,
                rg_options=rg_options,
                normalization=normalization,
                equalizer=equalizer,
            )
            if gapless_active or rust_active:
                self._stop_pcm_sink()
                worker = getattr(self, "_pcm_worker", None)
                if getattr(worker, "owns_output", False):
                    worker.configure(self.audio_output.device(), 1, 0, 1,
                                     enabled=False, playing=False)
                self.media_player.setAudioBufferOutput(None)
                if rust_active:
                    self.audio_output.setVolume(0.0)
                return
            gain_active = self._current_pcm_gain > 1.0
            worker = getattr(self, "_pcm_worker", None)
            owns_output = getattr(worker, "owns_output", False)
            needs_pcm = (gain_active or pitch_active or rate_active or live_speed
                         or (owns_output and self._pcm_equalizer_active()))
            if owns_output:
                worker.configure(
                    self.audio_output.device(), self.playback_speed,
                    self._pcm_pitch_shift(), self._current_pcm_gain,
                    enabled=needs_pcm
                            and not getattr(self, "_audio_output_unavailable", False)
                            and getattr(self, "_audio_device_dialog", None) is None,
                    playing=self.media_player.playbackState() == QMediaPlayer.PlaybackState.PlayingState,
                    live_speed=live_speed, pitch_linked=self._pitch_follows_speed(),
                )
            if not needs_pcm:
                # Keep the decoder's buffer output attached when returning to
                # native playback, so Qt does not reconfigure the renderer
                # during the handoff from processed audio.
                # The disabled worker (or _write_pcm_buffer's bypass guard)
                # ignores buffers until processing is needed again.
                self._stop_pcm_sink()
                worker = getattr(self, "_pcm_worker", None)
                if worker is not None:
                    worker.reset()
                else:
                    reset_pcm_pitch_state()
                self.audio_output.setVolume(self._current_pcm_gain)
                return

            output = getattr(self, "_pcm_buffer_output", None)
            if refresh_format or output is None:
                self._stop_pcm_sink()
                if output is not None:
                    output.deleteLater()
                output = QAudioBufferOutput(
                    self.audio_output.device().preferredFormat(), self
                )
                if owns_output:
                    worker.connect_buffer_output(output)
                else:
                    output.audioBufferReceived.connect(self._write_pcm_buffer)
                self._pcm_buffer_output = output

            if self.media_player.audioBufferOutput() is not output:
                self.media_player.setAudioBufferOutput(output)

            # Keep the native player audible until the processed sink has
            # successfully started. This avoids muting playback if Qt cannot
            # provide a decoded buffer for the selected output device.
            if self._pcm_sink is not None:
                self._pcm_sink.setVolume(min(1.0, self._current_pcm_gain))
            self.audio_output.setVolume(
                0.0 if getattr(self, "_pcm_route_active", False)
                else min(1.0, self._current_pcm_gain)
            )


        def _write_pcm_buffer(self, buffer):
            worker = getattr(self, "_pcm_worker", None)
            if getattr(worker, "owns_output", False):
                worker.receive_buffer(buffer)
                return
            if (getattr(self, "_audio_output_unavailable", False)
                    or getattr(self, "_audio_device_dialog", None) is not None):
                return
            if (getattr(self, "_current_pcm_gain", 1.0) <= 1.0
                    and abs(self._pcm_pitch_shift()) < 0.001
                    and not self._pcm_rate_active()):
                return

            if buffer.isValid():
                data = bytes(buffer.data())
                if not data:
                    return
                audio_format = self._pcm_rate_format = buffer.format()
            else:
                audio_format = getattr(self, "_pcm_rate_format", None)
                if audio_format is None:
                    return
                data = b""
            worker = getattr(self, "_pcm_worker", None)
            if worker is not None:
                worker.submit(data, audio_format, self.playback_speed,
                              self._pcm_pitch_shift(), self._current_pcm_gain)
                return
            try:
                rate_processor = getattr(self, "_pcm_rate_processor", None)
                if rate_processor is None:
                    rate_processor = self._pcm_rate_processor = PcmRateProcessor()
                pcm = (rate_processor.process(
                    data, audio_format.sampleFormat(), audio_format.channelCount(),
                    self.playback_speed,
                    sample_rate=audio_format.sampleRate(),
                ) if data else rate_processor.flush())
                pcm = apply_pcm_pitch_to_bytes(
                    pcm, audio_format.sampleFormat(), audio_format.channelCount(),
                    audio_format.sampleRate(),
                    self._pcm_pitch_shift(),
                )
                if not data:
                    pcm += flush_pcm_pitch_state()
                if self._current_pcm_gain > 1.0:
                    pcm = apply_pcm_gain_to_bytes(
                        pcm, audio_format.sampleFormat(), self._current_pcm_gain,
                    )
                self._accept_processed_pcm((pcm, audio_format,
                    abs(self._pcm_pitch_shift()) < 0.001
                    or getattr(apply_pcm_pitch_to_bytes, "_started", False)))
            except (ImportError, ValueError, RuntimeError, OSError) as error:
                self._pcm_output_failed(error)


        def _accept_processed_pcm(self, result):
            pcm, audio_format, started = result
            if not pcm or not started:
                return
            try:
                if self._pcm_sink is None or self._pcm_sink.format() != audio_format:
                    self._stop_pcm_sink()
                    self._pcm_sink = QAudioSink(
                        self.audio_output.device(), audio_format, self
                    )
                    self._pcm_sink.setVolume(min(1.0, self._current_pcm_gain))
                    self._pcm_sink.setBufferSize(
                        max(audio_format.bytesForDuration(30_000), audio_format.bytesPerFrame())
                    )
                    self._pcm_sink_io = self._pcm_sink.start()
                    if self._pcm_sink_io is None:
                        raise RuntimeError("Qt could not start the PCM audio sink.")

                self._pcm_pending.extend(pcm)
                # Recover from a slow device or a burst of decoded callbacks
                # without letting old audio accumulate seconds of delay. Keep
                # at least one complete decoded block for large-buffer codecs.
                frame_size = audio_format.bytesPerFrame()
                pending_limit = max(audio_format.bytesForDuration(60_000), len(pcm))
                pending_limit -= pending_limit % frame_size
                excess = len(self._pcm_pending) - pending_limit
                if excess > 0:
                    del self._pcm_pending[:excess]
                self._drain_pcm_pending()
                if self.media_player.playbackState() == QMediaPlayer.PlaybackState.PausedState:
                    self._pcm_sink.suspend()
            except (ValueError, RuntimeError, OSError) as error:
                self._pcm_output_failed(error)


        def _drain_pcm_pending(self):
            sink = getattr(self, "_pcm_sink", None)
            output = getattr(self, "_pcm_sink_io", None)
            if sink is None or output is None or not self._pcm_pending:
                self._pcm_drain_timer.stop()
                return
            if self.media_player.playbackState() == QMediaPlayer.PlaybackState.PausedState:
                sink.suspend()
                self._pcm_drain_timer.stop()
                return

            frame_size = sink.format().bytesPerFrame()
            available = max(0, sink.bytesFree())
            chunk_size = min(available, len(self._pcm_pending))
            chunk_size -= chunk_size % frame_size
            if chunk_size:
                try:
                    written = output.write(bytes(self._pcm_pending[:chunk_size]))
                except (RuntimeError, OSError) as error:
                    self._pcm_output_failed(error)
                    return
                if written < 0:
                    self._pcm_output_failed("The PCM audio sink rejected audio data.")
                    return
                del self._pcm_pending[:written]
                if written > 0:
                    self._pcm_route_active = True
                    self.audio_output.setVolume(0.0)

            if self._pcm_pending:
                if not self._pcm_drain_timer.isActive():
                    self._pcm_drain_timer.start()
            else:
                self._pcm_drain_timer.stop()


        def _pcm_output_failed(self, error):
            end_pending = getattr(self, "_pcm_end_pending", False)
            self._pcm_end_pending = False
            self._live_rate_session = False
            recover = getattr(self, "_recover_disconnected_output", None)
            if recover is not None and recover():
                return
            worker = getattr(self, "_pcm_worker", None)
            if worker is not None:
                worker.reset()
            self._stop_pcm_sink()
            self.media_player.setAudioBufferOutput(None)
            self._pcm_buffer_output = None
            self.audio_output.setVolume(1.0)
            QMessageBox.warning(
                self,
                "Audio processing unavailable",
                f"Could not process decoded audio:\n{error}",
            )
            if end_pending:
                self.handle_media_status(QMediaPlayer.MediaStatus.EndOfMedia)


        def _sync_pcm_sink_state(self, state):
            if getattr(self, "_closing", False):
                return
            if (state == QMediaPlayer.PlaybackState.PlayingState
                    and getattr(self, "_pcm_end_pending", False)):
                self._flush_pcm_output()
            if (
                state == QMediaPlayer.PlaybackState.PlayingState
                and not getattr(self.media_player, "_gapless_active", False)
                and (getattr(self, "_current_pcm_gain", 1.0) > 1.0
                     or abs(self._pcm_pitch_shift()) >= 0.001
                     or self._pcm_rate_active()
                     or self._live_rate_session
                     or self._pcm_equalizer_active())
                and self._pcm_buffer_output is not None
                and self.media_player.audioBufferOutput()
                is not self._pcm_buffer_output
            ):
                self.media_player.setAudioBufferOutput(self._pcm_buffer_output)

            worker = getattr(self, "_pcm_worker", None)
            if getattr(worker, "owns_output", False):
                # Qt reports StoppedState before EndOfMedia; queued decoder
                # buffers may still be in flight. Manual stops already flush
                # before stopping Qt, while EndOfMedia requests the final drain.
                if (state == QMediaPlayer.PlaybackState.StoppedState
                        and worker.finish()):
                    self._pcm_end_pending = True
                    return
                worker.set_playing(state == QMediaPlayer.PlaybackState.PlayingState)
                return
            sink = getattr(self, "_pcm_sink", None)
            if state == QMediaPlayer.PlaybackState.StoppedState:
                self._flush_pcm_output()
                return
            if sink is None:
                return
            if state == QMediaPlayer.PlaybackState.PlayingState:
                sink.resume()
                self._drain_pcm_pending()
            elif state == QMediaPlayer.PlaybackState.PausedState:
                sink.suspend()
                self._pcm_drain_timer.stop()

        def _pcm_output_drained(self):
            if not getattr(self, "_pcm_end_pending", False):
                return
            self._flush_pcm_output()
            self.handle_media_status(QMediaPlayer.MediaStatus.EndOfMedia)


        def _warn_if_high_volume(self, value):
            if (
                value <= 150
                or self.playback_settings.get(
                    "high_volume_warning_shown", False
                )
            ):
                return
            self.playback_settings["high_volume_warning_shown"] = True
            save_playback_settings(self.playback_settings)
            QMessageBox.warning(
                self,
                "High volume",
                "Volume above 150% can cause severe clipping and may "
                "damage your hearing or speakers. Use care, especially "
                "with headphones.",
            )


        def handle_volume_change(self, value):
            if hasattr(self, "statistics"):
                # The slider already holds the new value; the recorder credits
                # the elapsed interval using its previous audible state.
                self._statistics_sample()
            if value > 0:
                self.last_volume = value
            self.playback_settings["volume"] = value
            self.volume_percentage_label.setText(f"{value}%")
            self.is_muted = value == 0
            self.audio_output.setMuted(self.is_muted)
            self._configure_pcm_volume(value)

            if (
                value > 150
                and not self.playback_settings.get(
                    "high_volume_warning_shown", False
                )
            ):
                self.playback_settings["high_volume_warning_shown"] = True
                save_playback_settings(self.playback_settings)
                QMessageBox.warning(
                    self,
                    "High volume",
                    "Volume above 150% can cause severe clipping and may "
                    "damage your hearing or speakers. Use care, especially "
                    "with headphones.",
                )

            if hasattr(self, "statistics"):
                self._statistics_rebase()
            self.mute_button.setText(
                "Unmute" if self.is_muted else "Mute"
            )

            self._warn_if_high_volume(value)


        def toggle_mute(self):
            self.is_muted = not self.is_muted

            if self.is_muted:
                self.last_volume = max(
                    1,
                    self.volume_slider.value(),
                )
                self.audio_output.setMuted(True)
                self.volume_slider.setValue(0)
            else:
                self.audio_output.setMuted(False)
                self.volume_slider.setValue(
                    self.last_volume
                )

            self.mute_button.setText(
                "Unmute" if self.is_muted else "Mute"
            )


        def _schedule_playback_settings_save(self):
            timer = getattr(self, "_playback_save_timer", None)
            if timer is None:
                save_playback_settings(self.playback_settings)
            else:
                timer.start()


        def handle_speed_change(self, value, *, live=False):
            if self._live_speed_locked:
                return
            if hasattr(self, "statistics"):
                self._statistics_sample()
            if abs(value - 100) <= 5:
                value = 100
            self.playback_settings["speed_percent"] = value
            self._schedule_playback_settings_save()
            self._apply_playback_speed(value / 100.0, live=live)


        def _set_live_speed_lock(self, locked):
            if locked == self._live_speed_locked:
                return
            self._statistics_sample()
            previous_shift = self._pcm_pitch_shift()
            previous_link = self._pitch_follows_speed()
            self._live_speed_locked = locked
            was_live = self._live_rate_session
            self._live_rate_session = False
            speed = 1.0 if locked else self.playback_settings.get("speed_percent", 100) / 100.0
            if was_live or speed != self.playback_speed or previous_link != self._pitch_follows_speed():
                self._apply_playback_speed(speed, previous_shift=previous_shift)
            dialog = getattr(self, "_pitch_options_dialog", None)
            if dialog is not None:
                dialog.set_speed_controls(round(speed * 100), self._pitch_follows_speed(), not locked)


        def _apply_playback_speed(self, speed, *, previous_shift=None, live=False):
            speed_changed = abs(self.playback_speed - speed) >= 0.001
            rust_speed = getattr(self.media_player, "rust_active", False) and (
                self._pitch_follows_speed() or getattr(self.media_player, "rust_independent_pitch", False)
            )
            worker = getattr(self, "_pcm_worker", None)
            prime_pitch = False
            if (live and speed_changed and not rust_speed and getattr(worker, "owns_output", False)
                    and self.media_player.playbackState() == QMediaPlayer.PlaybackState.PlayingState):
                # A route already processing EQ or gain may still be bypassing
                # pitch. Keep native playback audible for its one-time warmup.
                prime_pitch = (not self._live_rate_session and getattr(self, "_pcm_route_active", False)
                               and not self._pitch_follows_speed()
                               and abs(self._pcm_pitch_shift()) < 0.001)
                self._live_rate_session = True
            self.playback_speed = speed
            self.media_player.setPlaybackRate(speed)
            self._set_native_pitch_compensation()
            self.pitch_status_label.setText(
                f"{self._displayed_pitch_semitones():+.1f} st"
            )
            shift_changed = (previous_shift is not None
                             and abs(previous_shift - self._pcm_pitch_shift()) >= 0.001)
            if (not (rust_speed and self.media_player.rust_active)
                    and (prime_pitch or shift_changed or (speed_changed and not (live and self._live_rate_session)))):
                self._flush_pcm_output()
            if speed_changed and getattr(self, "_device_lyric_delay_ms", 0) and self.lyrics:
                self._refresh_playback_lyric_timing()
            self._configure_pcm_volume(self.volume_slider.value())


        def handle_pitch_link_change(self, linked):
            if self._live_speed_locked:
                return
            previous_shift = self._pcm_pitch_shift()
            self.pitch_linked_to_speed = bool(linked)
            self.playback_settings["pitch_linked_to_speed"] = self.pitch_linked_to_speed
            self._schedule_playback_settings_save()
            self._set_native_pitch_compensation()
            self.pitch_status_label.setText(
                f"{self._displayed_pitch_semitones():+.1f} st"
            )
            if abs(previous_shift - self._pcm_pitch_shift()) >= 0.001:
                self._flush_pcm_output()
            self._configure_pcm_volume(self.volume_slider.value())


        def _pitch_follows_speed(self):
            return not self._live_speed_locked and getattr(self, "pitch_linked_to_speed", False)


        def _set_native_pitch_compensation(self):
            """Keep Qt's direct-output fallback consistent with the link option."""
            setter = getattr(self.media_player, "setPitchCompensation", None)
            if setter is None:
                return
            try:
                setter(not self._pitch_follows_speed())
            except (RuntimeError, TypeError):
                # Some backends expose the API but keep compensation always on.
                pass


        def handle_pitch_change(self, mode, value):
            previous_shift = self._pcm_pitch_shift()
            value = float(value)
            if mode == "Octaves":
                semitones = value * 12.0
            elif mode == "Percent":
                semitones = 12.0 * math.log2(max(0.01, value) / 100.0)
            else:
                semitones = value
            self.pitch_semitones = max(-24.0, min(24.0, float(semitones)))
            self.pitch_settings = {"mode": mode, "value": value}
            self.playback_settings["pitch_mode"] = mode
            self.playback_settings["pitch_value"] = value
            self._schedule_playback_settings_save()
            self.pitch_status_label.setText(
                f"{self._displayed_pitch_semitones():+.1f} st"
            )
            # Preserve analysis for fine adjustments. Octave jumps need fresh
            # context; native playback covers that single warmup.
            shift = self._pcm_pitch_shift()
            if (not getattr(self.media_player, "rust_active", False)
                    and ((abs(previous_shift) < 0.001) != (abs(shift) < 0.001)
                         or abs(previous_shift - shift) >= 12.0)):
                self._flush_pcm_output()
            self._configure_pcm_volume(self.volume_slider.value())


        def update_play_button(self, state):
            if self._stream_url is not None and state != QMediaPlayer.PlaybackState.PlayingState:
                self._stream_lyrics.suspend()
            if state == QMediaPlayer.PlaybackState.PlayingState and (
                getattr(self, "_audio_output_unavailable", False)
                or getattr(self, "_audio_device_dialog", None) is not None
            ):
                self.media_player.pause()
                return
            self._sync_pcm_sink_state(state)
            if state == QMediaPlayer.PlaybackState.PlayingState:
                self.play_button.setText("Pause")
            else:
                self.play_button.setText("Play")

            self.update_transport_buttons()


        def handle_media_status(self, status):
            if getattr(self, "_closing", False) or getattr(self, "_sleep_expired", False):
                return
            stream_url = getattr(self, "_stream_url", None)
            stream_error = getattr(self, "_stream_error", False)
            if stream_url is not None and not stream_error:
                if status == QMediaPlayer.MediaStatus.StalledMedia:
                    self.statusBar().showMessage(f"Buffering audio from {self._stream_url.host()}…")
                elif status in (QMediaPlayer.MediaStatus.LoadedMedia, QMediaPlayer.MediaStatus.BufferedMedia):
                    self.statusBar().clearMessage()
            if (
                status != QMediaPlayer.MediaStatus.EndOfMedia
                or self.media_player.mediaStatus()
                != QMediaPlayer.MediaStatus.EndOfMedia
            ):
                return

            timer = getattr(self, "sleep_timer", None)
            if timer is not None:
                timer.check()
                if getattr(self, "_sleep_expired", False):
                    return

            if getattr(self, "_pcm_end_pending", False):
                return
            worker = getattr(self, "_pcm_worker", None)
            if getattr(worker, "owns_output", False) and worker.finish(decoder_finished=True):
                self._pcm_end_pending = True
                return

            if timer is not None and self._sleep_before_advance():
                return

            if stream_url is not None:
                self._set_live_playback_delayed(False)
                self._stream_lyrics.reset()
                self.media_player.setSource(QUrl())
                self.statusBar().showMessage("Network stream ended. Press Play to reconnect.")
                return

            if hasattr(self, "_check_ab_loop") and self._check_ab_loop(at_end=True):
                return

            after = getattr(self, "playback_settings", {}).get(
                "after_playback", "next_track"
            )
            remaining = getattr(self, "_repeat_remaining", None)
            if remaining is not None:
                self._repeat_remaining -= 1
                if self._repeat_remaining > 0:
                    self._refresh_repeat()
                    after = "repeat_track"
                else:
                    self._clear_counted_repeat()

            # Repeat Track takes priority over normal progression.
            if after == "repeat_track":
                if getattr(self.media_player, "_gapless_handoff", False):
                    self.load_audio(str(self.current_audio_path))
                    self.media_player.play()
                    return
                self._flush_pcm_output()
                if hasattr(self, "statistics"):
                    self._statistics_track_started()
                self.media_player.setPosition(0)
                self.media_player.play()
                return

            paths = self._playback_paths()
            if not paths:
                self.stop_playback()
                return

            current = self._active_index(paths)

            # An explicit Play next request also takes precedence over shuffle
            # and can point earlier in the list after a manual reorder.
            if (getattr(self, "playback_settings", {}).get("play_mode", "library") == "playlist"
                    and getattr(self, "_priority_queue_indices", [])):
                self.next_track()
                return

            # Shuffle always selects another item when possible.
            if getattr(self, "shuffle_enabled", False):
                if len(paths) > 1:
                    self.next_track()
                elif after == "repeat_all":
                    self._load_playback_index(paths, 0)
                else:
                    self.stop_playback()
                return

            # Sequential playback: continue normally, then apply After Playback
            # only when the end of the active Playlist/Library pool is reached.
            if current + 1 < len(paths):
                self.next_track()
            elif after == "repeat_all":
                self._load_playback_index(paths, 0)
            else:
                self.stop_playback()

        def position_changed(self, position_ms):
            if self._stream_url is not None:
                self._stream_lyrics.observe()
            self._record_station_history(position_ms)
            timer = getattr(self, "sleep_timer", None)
            if timer is not None:
                timer.check()
            # Recover after a missed duration notification or transient zero.
            duration = self.media_player.duration()
            if duration > 0 and self.seek_slider.maximum() != duration:
                self.duration_changed(duration)
            # Losing mouse capture can omit the release event. Clear the drag
            # without seeking back to a stale handle value on the next tick.
            if (self.seek_slider.isSliderDown()
                    and not QApplication.mouseButtons() & Qt.MouseButton.LeftButton):
                with QSignalBlocker(self.seek_slider):
                    self.seek_slider.setSliderDown(False)
                self.is_seeking = False
            # The slider's real interaction state is authoritative.  A rare missed
            # sliderReleased signal used to leave is_seeking=True forever, freezing
            # the seekbar until the user changed tracks.
            if not self.seek_slider.isSliderDown():
                self.seek_slider.setValue(
                    position_ms
                )

            self.current_time_label.setText(
                self._format_position_time(position_ms)
            )

            if hasattr(self, "waveform_widget"):
                self.waveform_widget.set_position(position_ms)

            self.update_lyrics(position_ms)

            if getattr(self, "plugin_manager", None) is not None:
                # Plugins rarely need backend-rate position ticks. Throttle the
                # broadcast while preserving immediate updates after seeks.
                last = getattr(self, "_last_plugin_position_emit", None)
                if last is None or abs(int(position_ms) - last) >= 100:
                    self._last_plugin_position_emit = int(position_ms)
                    self.plugin_manager.emit("position_changed", position_ms=int(position_ms))


        def duration_changed(self, duration_ms):
            self.seek_slider.setRange(
                0,
                duration_ms
            )
            if self._stream_url is None:
                self.duration_label.setText(self.format_time(duration_ms))
            else:
                self._update_stream_seekability()
            self.current_time_label.setText(
                self._format_position_time(self.media_player.position())
            )

            if hasattr(self, "waveform_widget"):
                self.waveform_widget.set_duration(duration_ms)

            if getattr(self, "plugin_manager", None) is not None:
                self.plugin_manager.emit("duration_changed", duration_ms=int(duration_ms))


        def format_time(self, milliseconds):
            total_seconds = max(0, int(milliseconds / 1000))
            minutes, seconds = divmod(total_seconds, 60)
            hours, minutes = divmod(minutes, 60)

            if hours:
                return f"{hours}:{minutes:02d}:{seconds:02d}"

            return f"{minutes}:{seconds:02d}"


        def toggle_time_display(self):
            if self._is_live_stream():
                return
            self.show_remaining_time = not getattr(
                self, "show_remaining_time", False
            )
            if hasattr(self, "current_time_label"):
                self._update_time_display_tooltip()
                self.current_time_label.setText(
                    self._format_position_time(self.media_player.position())
                )

        def _update_time_display_tooltip(self, live=False):
            remaining = getattr(self, "show_remaining_time", False)
            text = "Click to show elapsed time" if remaining else "Click to show remaining time"
            self.current_time_label.setToolTip("" if live else text)


        def _format_position_time(self, position_ms):
            if (getattr(self, "show_remaining_time", False)
                    and (self._stream_url is None or self.media_player.duration() > 0)):
                remaining_ms = max(
                    0, self.media_player.duration() - int(position_ms)
                )
                return f"-{self.format_time(remaining_ms)}"
            return self.format_time(position_ms)


        def set_radio_auto_lyrics(self, enabled):
            self.playback_settings["radio_auto_lyrics"] = enabled
            self._schedule_playback_settings_save()
            self._apply_radio_lyrics_preference()


        def set_resume_live_from_buffer(self, enabled):
            self.playback_settings["resume_live_from_buffer"] = enabled
            self._schedule_playback_settings_save()


        def _apply_radio_lyrics_preference(self):
            enabled = self.playback_settings.get("radio_auto_lyrics", False)
            dialog = getattr(self, "_network_playback_dialog", None)
            if dialog is not None:
                dialog.sync_playback_preferences()
            if enabled and self._live_playback_delayed:
                self._stream_lyrics.wait_for_live()
            elif enabled:
                self._stream_lyrics.observe()
            else:
                self._stream_lyrics.reset()
