"""Queue operations shared by the player and queue dialog."""

from pathlib import Path

from core.playlists import path_key


class QueueControllerMixin:
    def _notify_queue_changed(self):
        invalidate = getattr(self, "_invalidate_gapless_preload", None)
        if invalidate is not None:
            invalidate(refresh=True)
        self.update_transport_buttons()
        self.queue_changed.emit()

    def _activate_queue(self):
        if self.playback_settings.get("play_mode", "library") != "playlist":
            self.set_playback_source("playlist")

    def enqueue_tracks(self, paths, *, play_next=False):
        paths = [Path(path).expanduser().resolve() for path in paths]
        if not paths:
            return
        self._activate_queue()
        index = self.current_index + 1 if play_next else len(self.playlist)
        index = max(0, min(index, len(self.playlist)))
        priority = [i + len(paths) if i >= index else i
                    for i in getattr(self, "_priority_queue_indices", [])]
        self.playlist[index:index] = paths
        if play_next:
            priority = list(range(index, index + len(paths))) + priority
        self._priority_queue_indices = priority
        if self.current_index >= index:
            self.current_index += len(paths)
        if self.current_audio_path is None and getattr(self, "_stream_url", None) is None:
            self.current_index = 0
            self.load_audio(str(self.playlist[0]))
            self._priority_queue_indices = [i for i in priority if i != 0]
        self._notify_queue_changed()

    def reorder_queue(self, order, *, priority=None):
        # Indices identify occurrences, so repeated tracks stay distinct.
        if len(order) != len(self.playlist) or sorted(order) != list(range(len(self.playlist))):
            return
        inverse = {old: new for new, old in enumerate(order)}
        self.playlist = [self.playlist[i] for i in order]
        self.current_index = inverse.get(self.current_index, -1)
        if priority is None:
            self._priority_queue_indices = sorted(
                {inverse[i] for i in getattr(self, "_priority_queue_indices", []) if i in inverse}
            )
        else:
            self._priority_queue_indices = [inverse[i] for i in priority]
        self._notify_queue_changed()

    def move_queue_tracks_next(self, indices):
        selected = sorted({i for i in indices if 0 <= i < len(self.playlist) and i != self.current_index})
        if not selected:
            return
        self._activate_queue()
        remaining = [i for i in range(len(self.playlist)) if i not in selected]
        insert_at = remaining.index(self.current_index) + 1 if self.current_index in remaining else 0
        order = remaining[:insert_at] + selected + remaining[insert_at:]
        priority = selected + [i for i in self._priority_queue_indices if i not in selected]
        self.reorder_queue(order, priority=priority)

    def play_queue_index(self, index):
        if not 0 <= index < len(self.playlist):
            return
        self._activate_queue()
        self._clear_shuffle_history()
        self.current_index = index
        self._priority_queue_indices = [i for i in getattr(self, "_priority_queue_indices", []) if i != index]
        if self.load_audio(str(self.playlist[index])) is not False:
            self.media_player.play()

    def remove_queue_tracks(self, indices):
        removed = {i for i in indices if 0 <= i < len(self.playlist)}
        if not removed:
            return
        current = self.current_index
        remaining = [i for i in range(len(self.playlist)) if i not in removed]
        inverse = {old: new for new, old in enumerate(remaining)}
        self.playlist = [self.playlist[i] for i in remaining]
        self._priority_queue_indices = [inverse[i] for i in getattr(self, "_priority_queue_indices", []) if i in inverse]
        if not self.playlist:
            self.clear_queue()
            return
        if current in removed and self.playback_settings.get("play_mode", "library") == "playlist":
            was_playing = self.media_player.isPlaying()
            self.current_index = min(sum(i < current for i in remaining), len(self.playlist) - 1)
            allow_autoplay = self.load_audio(str(self.playlist[self.current_index]))
            if was_playing and allow_autoplay is not False:
                self.media_player.play()
        else:
            self.current_index = inverse.get(current, -1)
        self._notify_queue_changed()

    def clear_queue(self):
        self.playlist = []
        self.current_index = -1
        self._priority_queue_indices = []
        if (self.playback_settings.get("play_mode", "library") == "library"
                or getattr(self, "_stream_url", None) is not None):
            self._notify_queue_changed()
            return
        self._cancel_lyrics_search()
        self.stop_playback()
        if hasattr(self, "_suspend_ab_loop"):
            self._suspend_ab_loop()
        self.current_audio_path = None
        self.current_lyrics_path = None
        self.lyric_lines = []
        self.lyrics = []
        self.lyric_times = []
        self.scrolling_lyrics_widget.clear()
        self.waveform_widget.set_lyric_times([])
        self.setWindowTitle("LRCPlus")
        self._notify_queue_changed()

    def replace_queue(self, paths):
        paths = [Path(path).expanduser().resolve() for path in paths]
        self._activate_queue()
        self._priority_queue_indices = []
        current = path_key(self.current_audio_path) if self.current_audio_path else None
        self.playlist = paths
        if not paths:
            self.clear_queue()
            return
        self.current_index = next((i for i, path in enumerate(paths) if path_key(path) == current), -1)
        # Keep playing when the current file also exists in the replacement.
        if self.current_index < 0 and getattr(self, "_stream_url", None) is None:
            self.current_index = 0
            self.load_audio(str(paths[0]))
        self._notify_queue_changed()
