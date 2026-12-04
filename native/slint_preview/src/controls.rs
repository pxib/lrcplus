use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::playback::Phase;
use crate::player_library::Repeat;
use crate::{PlaybackAction, PlaybackValue, Player, Preview, Transport};

impl Player {
    pub(super) fn effective_volume(&self) -> u8 {
        if self.library.muted {
            0
        } else {
            self.library.volume
        }
    }

    pub(super) fn sync_modes(&self, ui: &Preview) {
        ui.set_can_previous(self.library.adjacent(false, false).is_some());
        ui.set_can_next(self.library.adjacent(true, false).is_some());
        ui.set_shuffle(self.library.shuffle);
        ui.set_repeat_label(
            match self.library.repeat {
                Repeat::Off => "Repeat: Off",
                Repeat::All => "Repeat: Queue",
                Repeat::Track => "Repeat: Track",
            }
            .into(),
        );
        ui.set_muted(self.library.muted);
        ui.set_gapless(self.library.gapless);
    }

    fn settings_changed(&mut self) {
        self.settings_save_at = Some(Instant::now() + Duration::from_millis(400));
    }

    pub(super) fn flush_settings(&mut self, ui: &Preview) {
        if self.settings_save_at.take().is_some() {
            if let Err(error) = self.save_session() {
                ui.set_queue_notice(error.into());
            }
        }
    }

    pub(super) fn apply_action(&mut self, action: PlaybackAction, ui: &Preview) {
        match action {
            PlaybackAction::Previous | PlaybackAction::Next => {
                self.advance(action == PlaybackAction::Next, false, ui);
                return;
            }
            PlaybackAction::SetA | PlaybackAction::SetB => {
                self.set_loop_point(action == PlaybackAction::SetA, ui);
                return;
            }
            PlaybackAction::ClearLoop => {
                self.clear_loop(ui);
                self.prepare_next();
                return;
            }
            PlaybackAction::Shuffle => self.library.toggle_shuffle(),
            PlaybackAction::Repeat => {
                self.library.repeat = match self.library.repeat {
                    Repeat::Off => Repeat::All,
                    Repeat::All => Repeat::Track,
                    Repeat::Track => Repeat::Off,
                };
            }
            PlaybackAction::Mute => {
                self.library.muted = !self.library.muted;
                self.apply_volume();
            }
            PlaybackAction::Gapless => self.library.gapless = !self.library.gapless,
        }
        self.sync_modes(ui);
        self.prepare_next();
        self.settings_changed();
    }

    pub(super) fn apply_value(&mut self, setting: PlaybackValue, value: f32, ui: &Preview) {
        match setting {
            PlaybackValue::Volume => {
                self.library.volume = value.round().clamp(0.0, 100.0) as u8;
                self.library.muted = false;
                self.apply_volume();
            }
            PlaybackValue::Speed => {
                let speed = value.round().clamp(25.0, 200.0) as u16;
                match &mut self.transport {
                    Transport::Preview(clock) => {
                        clock.position = clock.position(self.duration, self.library.speed);
                        clock.started = clock.started.map(|_| Instant::now());
                    }
                    Transport::Audio(audio) => audio.set_speed(speed),
                }
                self.library.speed = speed;
            }
            PlaybackValue::Crossfade => {
                self.library.crossfade_ms =
                    ((value * 2.0).round() * 500.0).clamp(0.0, 10_000.0) as u32;
                ui.set_crossfade(self.library.crossfade_ms as f32 / 1000.0);
                if self.library.crossfade_ms > 0 {
                    self.library.gapless = true;
                }
            }
        }
        self.sync_modes(ui);
        self.prepare_next();
        self.settings_changed();
    }

    fn apply_volume(&self) {
        if let Transport::Audio(audio) = &self.transport {
            audio.set_volume(self.effective_volume());
        }
    }

    fn advance(&mut self, forward: bool, automatic: bool, ui: &Preview) {
        let Some(row) = self.library.adjacent(forward, automatic) else {
            return;
        };
        if self.library.current == Some(row) {
            if let Transport::Audio(audio) = &mut self.transport {
                if audio.ready() {
                    audio.seek(0);
                    if audio.phase != Phase::Playing {
                        audio.toggle();
                    }
                    self.prepare_next();
                    return;
                }
            }
        }
        self.open_track(row, None, true, ui);
        self.settings_changed();
    }

    pub(super) fn prepare_next(&mut self) {
        let Transport::Audio(audio) = &mut self.transport else {
            return;
        };
        let prepare = matches!(audio.phase, Phase::Playing | Phase::Paused)
            && self.library.gapless
            && self.library.speed == 100
            && self.loop_end.is_none();
        let next = if prepare {
            self.library
                .adjacent(true, true)
                .and_then(|row| self.library.queue.get(row))
        } else {
            None
        };
        let crossfade_ms = if next.is_some() {
            self.library.crossfade_ms
        } else {
            0
        };
        audio.prepare_next(next.map(PathBuf::as_path), crossfade_ms);
    }

    pub(super) fn poll_audio(&mut self, ui: &Preview) {
        let Transport::Audio(audio) = &mut self.transport else {
            return;
        };
        let before = audio.phase;
        audio.poll();
        if audio.transition_pending() {
            let next = self
                .library
                .adjacent(true, true)
                .and_then(|row| self.library.queue.get(row).map(|path| (row, path)));
            let accepted = audio.accept_transition(next.map(|(_, path)| path.as_path()));
            if let Some((row, path)) = next.filter(|_| accepted) {
                let path = path.clone();
                self.library.select(row);
                self.load_track_lyrics(row, &path, None, ui);
                self.settings_changed();
                self.prepare_next();
                return;
            }
        }
        if matches!(audio.phase, Phase::Playing | Phase::Ended) {
            if let (Some(start), Some(end)) = (self.loop_start, self.loop_end) {
                if audio.position >= end {
                    let ended = audio.phase == Phase::Ended;
                    audio.seek(start);
                    if ended {
                        audio.toggle();
                    }
                    self.prepare_next();
                    return;
                }
            } else if before == Phase::Playing && audio.phase == Phase::Ended {
                self.advance(true, true, ui);
                return;
            }
        }
        if before != Phase::Playing && audio.phase == Phase::Playing {
            self.prepare_next();
        }
    }

    fn set_loop_point(&mut self, start: bool, ui: &Preview) {
        let Transport::Audio(audio) = &self.transport else {
            return;
        };
        if !audio.seekable() {
            return;
        }
        let position = audio.position;
        if start {
            self.loop_start = Some(position);
            self.loop_end = None;
        } else if let Some(a) = self.loop_start {
            if position.saturating_sub(a) < 100 {
                ui.set_loop_notice("Set B at least 100 ms after A.".into());
                return;
            }
            self.loop_end = Some(position);
            self.seek(a);
        }
        self.publish_loop(ui);
        self.prepare_next();
    }

    pub(super) fn clear_loop(&mut self, ui: &Preview) {
        self.loop_start = None;
        self.loop_end = None;
        self.publish_loop(ui);
    }

    fn publish_loop(&self, ui: &Preview) {
        ui.set_loop_a(self.loop_start.map_or(-1.0, |ms| ms as f32 / 1000.0));
        ui.set_loop_b(self.loop_end.map_or(-1.0, |ms| ms as f32 / 1000.0));
        ui.set_loop_notice("".into());
    }
}
