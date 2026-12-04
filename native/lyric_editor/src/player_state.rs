use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::lyric_source::matching_lyrics;
use crate::playback::{Phase, Playback};
use crate::player_library::{self, Imported, Library, View};
use crate::player_lyrics::Lyrics;

#[derive(Default)]
pub struct Loop {
    pub start: Option<u64>,
    pub end: Option<u64>,
}

struct EditorSession {
    track: PathBuf,
    child: Child,
}

pub struct State {
    pub playback: Playback,
    pub library: Library,
    pub view: View,
    pub save_at: Option<Instant>,
    open_jobs: VecDeque<(Receiver<Imported>, bool)>,
    pub notice: String,
    pub ab_loop: Loop,
    pub sleep_until: Option<Instant>,
    pub lyric_offset: i32,
    pub scrubbing: Option<u64>,
    pub manual_lyrics: Option<PathBuf>,
    pub lyric_path: Option<PathBuf>,
    pub lyrics: Result<Option<Lyrics>, String>,
    editors: Vec<EditorSession>,
}

impl Default for State {
    fn default() -> Self {
        let (library, error) = Library::load();
        Self {
            playback: Playback::default(),
            library,
            view: View::Queue,
            save_at: None,
            open_jobs: VecDeque::new(),
            notice: error.unwrap_or_default(),
            ab_loop: Loop::default(),
            sleep_until: None,
            lyric_offset: 0,
            scrubbing: None,
            manual_lyrics: None,
            lyric_path: None,
            lyrics: Ok(None),
            editors: Vec::new(),
        }
    }
}

impl State {
    pub fn load_row(&mut self, row: usize, autoplay: bool) {
        let Some(path) = self.library.select(row) else {
            return;
        };
        self.playback
            .open(path, self.volume(), self.library.speed, autoplay);
        if self.library.equalizer.is_some() {
            self.playback.set_equalizer(self.library.equalizer);
        }
        self.track_changed();
        self.prepare_next();
    }

    fn track_changed(&mut self) {
        self.scrubbing = None;
        self.manual_lyrics = None;
        self.ab_loop = Loop::default();
        self.lyric_offset = 0;
        self.reload_lyrics();
        self.changed();
    }

    pub fn prepare_next(&mut self) {
        let next =
            if self.library.gapless && self.library.speed == 100 && self.ab_loop.end.is_none() {
                self.library
                    .adjacent(true, true)
                    .and_then(|row| self.library.queue.get(row))
            } else {
                None
            };
        self.playback
            .prepare_next(next.map(PathBuf::as_path), self.library.crossfade_ms);
    }

    pub fn adjacent(&mut self, forward: bool, automatic: bool) -> bool {
        let Some(row) = self.library.adjacent(forward, automatic) else {
            return false;
        };
        if self.library.current == Some(row) && self.playback.ready() {
            self.playback.seek(0);
            if self.playback.phase != Phase::Playing {
                self.playback.toggle();
            }
            self.scrubbing = None;
            self.prepare_next();
            return false;
        }
        self.load_row(row, true);
        true
    }

    pub fn import(&mut self, paths: Vec<PathBuf>, replace: bool) {
        if paths.is_empty() {
            return;
        }
        let (send, receive) = mpsc::channel();
        match std::thread::Builder::new().spawn(move || {
            let _ = send.send(player_library::import(paths));
        }) {
            Ok(_) => {
                self.open_jobs.push_back((receive, replace));
                self.notice = "Finding tracks…".into();
            }
            Err(error) => self.notice = format!("Could not start the import. {error}"),
        }
    }

    pub fn poll_import(&mut self) -> bool {
        let Some((receiver, replace)) = self.open_jobs.front() else {
            return false;
        };
        let replace = *replace;
        let imported = match receiver.try_recv() {
            Ok(imported) => imported,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Imported {
                error: Some("The import stopped before it finished.".into()),
                ..Imported::default()
            },
        };
        self.open_jobs.pop_front();
        let count = imported.paths.len();
        self.notice = if let Some(error) = imported.error {
            error
        } else if count == 0 {
            "No playable audio files found".into()
        } else if imported.skipped > 0 {
            format!("Added {count} tracks · skipped {}", imported.skipped)
        } else {
            format!("Added {count} tracks")
        };
        if count > 0 {
            if replace {
                self.library.clear_queue();
            }
            let first = self.library.add(imported.paths);
            if replace || self.playback.path.is_none() {
                self.load_row(first, replace);
            }
            self.view = View::Queue;
            self.changed();
        }
        true
    }

    pub fn volume(&self) -> u8 {
        if self.library.muted {
            0
        } else {
            self.library.volume
        }
    }

    pub fn changed(&mut self) {
        self.save_at = Some(Instant::now() + Duration::from_millis(500));
    }

    pub fn save(&mut self) {
        if self.save_at.take().is_none() {
            return;
        }
        if let Err(error) = self.library.save() {
            self.notice = error;
        }
    }

    pub fn offset(&self, lyrics: &Lyrics) -> f64 {
        lyrics.offset + f64::from(self.lyric_offset)
    }

    pub fn seek(&mut self, position: u64) {
        self.scrubbing = None;
        self.playback.seek(position);
    }

    pub fn poll_playback(&mut self) -> bool {
        let now = Instant::now();
        let slept = self.sleep_until.is_some_and(|deadline| now >= deadline);
        if slept {
            self.sleep_until = None;
            self.playback.pause();
            self.notice = "Sleep timer finished".into();
        }
        let before = self.playback.phase;
        let changed = self.playback.poll();
        if self.playback.transition_pending() {
            let row = self.library.adjacent(true, true);
            let path = row
                .and_then(|row| self.library.queue.get(row))
                .map(PathBuf::as_path);
            if self.playback.accept_transition(path) {
                self.library.current = row;
                self.track_changed();
                self.prepare_next();
                return true;
            }
        }
        if changed && matches!(self.playback.phase, Phase::Playing | Phase::Ended) && !slept {
            if let (Some(start), Some(end)) = (self.ab_loop.start, self.ab_loop.end) {
                if self.playback.position >= end {
                    let ended = self.playback.phase == Phase::Ended;
                    self.seek(start);
                    if ended {
                        self.playback.toggle();
                    }
                    self.prepare_next();
                }
            } else if self.playback.phase == Phase::Ended && before == Phase::Playing {
                return self.adjacent(true, true);
            }
        }
        false
    }

    pub fn reload_lyrics(&mut self) {
        let path = self.manual_lyrics.clone().map_or_else(
            || {
                self.playback
                    .path
                    .as_deref()
                    .map_or(Ok(None), matching_lyrics)
            },
            |path| Ok(Some(path)),
        );
        self.lyric_path = path.as_ref().ok().cloned().flatten();
        self.lyrics = path.and_then(|path| path.as_deref().map(Lyrics::open).transpose());
    }

    pub fn reap_editors(&mut self) -> bool {
        let mut reload = false;
        let track = self.playback.path.as_deref();
        self.editors.retain_mut(|session| {
            let running = matches!(session.child.try_wait(), Ok(None));
            reload |= !running && track == Some(session.track.as_path());
            running
        });
        if reload {
            self.reload_lyrics();
        }
        reload
    }
}

impl State {
    pub fn edit_lyrics(&mut self) -> Result<(), String> {
        let Some(track) = self.playback.path.clone() else {
            return Ok(());
        };
        const EDITOR: &str = "lrcplus-lyric-editor.exe";
        let editor = std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name(EDITOR);
        let mut launch = Command::new(editor);
        launch.arg("--audio").arg(&track);
        if let Some(path) = &self.lyric_path {
            launch.arg(path);
        }
        let child = launch
            .spawn()
            .map_err(|error| format!("Could not start {EDITOR} beside LRCPlus. {error}"))?;
        self.playback.pause();
        self.editors.push(EditorSession { track, child });
        Ok(())
    }

    pub fn needs_background_poll(&self) -> bool {
        !self.open_jobs.is_empty() || !self.editors.is_empty()
    }
}
