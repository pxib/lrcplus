use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lrcplus_lyric_formats_v1::LyricLine;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const HELPER: &str = "lrcplus-audio-probe.exe";
const PROTOCOL: u64 = 7;
const START_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Empty,
    Loading,
    Paused,
    Playing,
    Ended,
    Failed,
}

pub struct Playback {
    worker: Option<Worker>,
    started: Instant,
    pub path: Option<PathBuf>,
    pub phase: Phase,
    pub duration: u64,
    pub position: u64,
    pub error: String,
    epoch: u64,
    autoplay: bool,
    successor: Option<(u64, PathBuf)>,
    successor_id: u64,
    crossfade_ms: u32,
    transition: Option<Transition>,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            worker: None,
            started: Instant::now(),
            path: None,
            phase: Phase::Empty,
            duration: 0,
            position: 0,
            error: String::new(),
            epoch: 0,
            autoplay: false,
            successor: None,
            successor_id: 0,
            crossfade_ms: 0,
            transition: None,
        }
    }
}

impl Playback {
    pub fn load(&mut self, path: PathBuf) {
        self.open(path, 25, 100, false);
    }

    pub fn open(&mut self, path: PathBuf, volume: u8, speed: u16, autoplay: bool) {
        *self = Self {
            path: Some(path),
            autoplay,
            ..Self::default()
        };
        let path = self.path.as_deref().unwrap();
        if !path.is_file() {
            self.fail("Audio file not found.".into());
            return;
        }
        match Worker::start(path, volume, speed) {
            Ok(worker) => {
                self.started = Instant::now();
                self.worker = Some(worker);
                self.phase = Phase::Loading;
            }
            Err(error) => self.fail(error),
        }
    }

    fn fail(&mut self, error: String) {
        self.worker = None;
        self.error = error;
        self.phase = Phase::Failed;
    }

    pub fn ready(&self) -> bool {
        matches!(self.phase, Phase::Paused | Phase::Playing | Phase::Ended)
    }

    pub fn seekable(&self) -> bool {
        self.ready() && self.duration > 0
    }

    pub fn set_volume(&self, percent: u8) {
        if let Some(worker) = &self.worker {
            worker.request(|pending| pending.volume = Some(percent));
        }
    }

    pub fn set_speed(&self, percent: u16) {
        if let Some(worker) = &self.worker {
            worker.request(|pending| pending.speed = Some(percent));
        }
    }

    pub fn set_equalizer(&self, bands: Option<[i8; 3]>) {
        if let Some(worker) = &self.worker {
            worker.request(|pending| pending.equalizer = Some(bands));
        }
    }

    pub fn pause(&mut self) {
        self.autoplay = false;
        if self.phase == Phase::Playing {
            self.toggle();
        }
    }

    pub fn prepare_next(&mut self, next: Option<&Path>, crossfade_ms: u32) {
        let Some(worker) = &self.worker else { return };
        let next = next.filter(|path| {
            path.to_str()
                .is_some_and(|text| !text.contains(['\n', '\r']))
        });
        let configure_fade = self.crossfade_ms != crossfade_ms;
        self.crossfade_ms = crossfade_ms;
        if configure_fade || self.successor.as_ref().map(|(_, path)| path.as_path()) != next {
            self.successor_id += 1;
            self.successor = next.map(|path| (self.successor_id, path.to_owned()));
            worker.request(|pending| {
                if configure_fade {
                    pending.crossfade_ms = Some((self.epoch, crossfade_ms));
                }
                pending.next = Some(NextTrack {
                    epoch: self.epoch,
                    track: self.successor.clone(),
                });
            });
        }
    }

    pub fn transition_pending(&self) -> bool {
        self.transition.is_some()
    }

    pub fn accept_transition(&mut self, expected: Option<&Path>) -> bool {
        let Some(transition) = self
            .transition
            .take()
            .filter(|transition| transition.epoch == self.epoch)
        else {
            return false;
        };
        let Some((id, path)) = &self.successor else {
            return false;
        };
        if *id != transition.id || Some(path.as_path()) != expected {
            return false;
        }
        self.path = self.successor.take().map(|(_, path)| path);
        self.position = transition.position;
        self.duration = transition.duration;
        if let Some(worker) = &self.worker {
            worker.request(|pending| pending.accept = Some(transition));
        }
        true
    }

    pub fn toggle(&mut self) {
        if !self.ready() {
            return;
        }
        let play = self.phase != Phase::Playing;
        if self.phase == Phase::Ended || (play && self.seekable() && self.position >= self.duration)
        {
            self.seek(0);
        }
        if let Some(worker) = &self.worker {
            worker.request(|pending| pending.playing = Some(play));
            self.phase = if play { Phase::Playing } else { Phase::Paused };
        }
    }

    pub fn seek(&mut self, position: u64) {
        if !self.seekable() {
            return;
        }
        self.epoch += 1;
        self.successor = None;
        self.transition = None;
        self.position = position.min(self.duration);
        if self.phase == Phase::Ended {
            self.phase = Phase::Paused;
        }
        if let Some(worker) = &self.worker {
            worker.request(|pending| {
                pending.seek = Some((self.epoch, self.position));
                pending.next = None;
            });
        }
    }

    pub fn poll(&mut self) -> bool {
        let Some(worker) = &mut self.worker else {
            return false;
        };
        let (ready, position, transition, error) = {
            let mut report = worker.report.lock().unwrap();
            (
                report.ready.take(),
                report.position.take(),
                report.transition.take(),
                report.error.clone(),
            )
        };
        let failed = match worker.child.try_wait() {
            Err(error) => Some(error.to_string()),
            Ok(Some(status)) => {
                Some(error.unwrap_or_else(|| format!("Audio helper stopped ({status}).")))
            }
            Ok(None) => None,
        };
        if let Some(error) = failed {
            self.fail(error);
            return true;
        }
        let mut changed = false;
        if self.phase == Phase::Loading {
            match ready {
                Some((duration, PROTOCOL)) => {
                    self.duration = duration;
                    self.phase = Phase::Paused;
                    if std::mem::take(&mut self.autoplay) {
                        self.toggle();
                    }
                    changed = true;
                }
                Some(_) => {
                    self.fail("The audio helper uses an incompatible playback protocol.".into());
                    return true;
                }
                None if self.started.elapsed() >= START_TIMEOUT => {
                    self.fail("The audio helper did not open the file or audio device.".into());
                    return true;
                }
                None => {}
            }
        }
        if let Some(position) =
            position.filter(|position| self.ready() && position.epoch == self.epoch)
        {
            changed |= self.position != position.ms || position.ended;
            self.position = position.ms;
            if position.ended {
                self.phase = Phase::Ended;
            }
        }
        if let Some(transition) = transition.filter(|transition| transition.epoch == self.epoch) {
            self.transition = Some(transition);
            changed = true;
        }
        changed
    }
}

#[derive(Default)]
struct Pending {
    playing: Option<bool>,
    seek: Option<(u64, u64)>,
    volume: Option<u8>,
    speed: Option<u16>,
    equalizer: Option<Option<[i8; 3]>>,
    next: Option<NextTrack>,
    crossfade_ms: Option<(u64, u32)>,
    accept: Option<Transition>,
}

struct NextTrack {
    epoch: u64,
    track: Option<(u64, PathBuf)>,
}

#[derive(Default)]
struct Reports {
    ready: Option<(u64, u64)>,
    position: Option<Position>,
    transition: Option<Transition>,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Position {
    epoch: u64,
    ms: u64,
    ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Transition {
    epoch: u64,
    id: u64,
    duration: u64,
    position: u64,
}

fn read_report(line: &str, report: &mut Reports) {
    let mut words = line.split_ascii_whitespace();
    let event = words.next();
    let mut values = words.map(|word| word.parse::<u64>().ok());
    match (
        event,
        values.next(),
        values.next(),
        values.next(),
        values.next(),
    ) {
        (Some("ready"), Some(Some(duration)), Some(Some(_)), Some(Some(protocol)), None) => {
            report.ready = Some((duration, protocol));
        }
        (
            Some("position" | "ended"),
            Some(Some(epoch)),
            Some(Some(ms)),
            Some(Some(_)),
            Some(Some(_)),
        ) if values.next().is_none() && report.position.is_none_or(|old| old.epoch <= epoch) => {
            report.position = Some(Position {
                epoch,
                ms,
                ended: event == Some("ended"),
            });
        }
        (
            Some("transition"),
            Some(Some(epoch)),
            Some(Some(id)),
            Some(Some(duration)),
            Some(Some(position)),
        ) if values.next().is_none()
            && report
                .transition
                .is_none_or(|old| (old.epoch, old.id) <= (epoch, id)) =>
        {
            report.transition = Some(Transition {
                epoch,
                id,
                duration,
                position,
            });
        }
        _ => {}
    }
}

struct Worker {
    child: Child,
    wake: Option<SyncSender<()>>,
    pending: Arc<Mutex<Pending>>,
    report: Arc<Mutex<Reports>>,
    threads: Vec<JoinHandle<()>>,
}

impl Worker {
    fn start(input: &Path, volume: u8, speed: u16) -> Result<Self, String> {
        let application = std::env::current_exe().map_err(|error| error.to_string())?;
        let helper = application.with_file_name(HELPER);
        let mut child = Command::new(&helper)
            .arg(input)
            .args(["--transport", "--volume"])
            .arg((f64::from(volume) / 100.0).to_string())
            .arg("--speed")
            .arg((f64::from(speed) / 100.0).to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Could not start {HELPER} beside LRCPlus. {error}"))?;
        let mut commands = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let diagnostics = child.stderr.take().unwrap();
        let (wake, events) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(Pending::default()));
        let report = Arc::new(Mutex::new(Reports::default()));
        let send = Arc::clone(&pending);
        let writer = thread::spawn(move || {
            let _ = (|| -> io::Result<()> {
                while events.recv().is_ok() {
                    let pending = std::mem::take(&mut *send.lock().unwrap());
                    if let Some(transition) = pending.accept {
                        writeln!(commands, "accept {} {}", transition.epoch, transition.id)?;
                    }
                    if let Some((epoch, position)) = pending.seek {
                        writeln!(commands, "seek {epoch} {position}")?;
                    }
                    if let Some(volume) = pending.volume {
                        writeln!(commands, "volume {}", f64::from(volume) / 100.0)?;
                    }
                    if let Some(speed) = pending.speed {
                        writeln!(commands, "speed {}", f64::from(speed) / 100.0)?;
                    }
                    if let Some(bands) = pending.equalizer {
                        if let Some([bass, middle, treble]) = bands {
                            let preamp = -[bass, middle, treble, 0].into_iter().max().unwrap();
                            writeln!(commands, "equalizer {preamp} low_shelf 120 {bass} 0.71 bell 1000 {middle} 0.9 high_shelf 7000 {treble} 0.71")?;
                        } else {
                            writeln!(commands, "equalizer 0")?;
                        }
                    }
                    if let Some((epoch, crossfade)) = pending.crossfade_ms {
                        writeln!(commands, "clear-next {epoch}")?;
                        writeln!(commands, "crossfade {crossfade}")?;
                    }
                    if let Some(next) = pending.next {
                        if let Some((id, path)) = next.track {
                            writeln!(commands, "next {} {id} 1 {}", next.epoch, path.display())?;
                        } else {
                            writeln!(commands, "clear-next {}", next.epoch)?;
                        }
                    }
                    if let Some(play) = pending.playing {
                        commands.write_all(if play { b"play\n" } else { b"pause\n" })?;
                    }
                }
                Ok(())
            })();
        });
        let receive = Arc::clone(&report);
        let reader = thread::spawn(move || {
            let mut output = BufReader::new(output);
            let mut line = String::new();
            while output.read_line(&mut line).is_ok_and(|read| read != 0) {
                read_report(&line, &mut receive.lock().unwrap());
                line.clear();
            }
        });
        let receive = Arc::clone(&report);
        let errors = thread::spawn(move || {
            for line in BufReader::new(diagnostics).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    receive.lock().unwrap().error = Some(line);
                }
            }
        });
        Ok(Self {
            child,
            wake: Some(wake),
            pending,
            report,
            threads: vec![writer, reader, errors],
        })
    }

    fn request(&self, update: impl FnOnce(&mut Pending)) {
        update(&mut self.pending.lock().unwrap());
        let _ = self.wake.as_ref().unwrap().try_send(());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.wake.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

pub fn trackbar_range(duration: u64) -> u64 {
    duration.clamp(1, i32::MAX as u64)
}

pub fn to_trackbar(ms: u64, duration: u64) -> u64 {
    (u128::from(ms.min(duration)) * u128::from(trackbar_range(duration))
        / u128::from(duration.max(1))) as u64
}

pub fn from_trackbar(value: u64, duration: u64) -> u64 {
    (u128::from(value) * u128::from(duration) / u128::from(trackbar_range(duration))) as u64
}

#[derive(Default)]
pub struct Timeline(Vec<(f64, usize)>);

impl Timeline {
    pub fn new(lines: &[LyricLine]) -> Self {
        Self::from_starts(lines.iter().map(|line| line.start))
    }

    pub fn from_starts(starts: impl IntoIterator<Item = f64>) -> Self {
        let mut rows: Vec<_> = starts
            .into_iter()
            .enumerate()
            .map(|(row, start)| (start, row))
            .collect();
        rows.sort_by(|(a, i), (b, j)| a.total_cmp(b).then(i.cmp(j)));
        Self(rows)
    }

    pub fn at(&self, position_ms: u64, offset_ms: f64) -> Option<usize> {
        let position = (position_ms as f64 - offset_ms) / 1000.0;
        let next = self.0.partition_point(|(start, _)| *start <= position);
        next.checked_sub(1).map(|index| self.0[index].1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_audio_time_with_offset_and_duplicate_starts_in_source_order() {
        let lines = [2.0, 0.5, 2.0].map(|start| LyricLine {
            start,
            ..Default::default()
        });
        let timeline = Timeline::new(&lines);
        assert_eq!(timeline.at(624, 125.0), None);
        assert_eq!(timeline.at(625, 125.0), Some(1));
        assert_eq!(timeline.at(2125, 125.0), Some(2));
    }

    #[test]
    fn stale_reports_cannot_replace_a_new_seek_position() {
        let mut report = Reports::default();
        read_report("ready 30000 48000 7", &mut report);
        read_report("position 2 1000 0 10000", &mut report);
        read_report("ended 1 30000 0 10000", &mut report);
        assert_eq!(report.ready, Some((30000, PROTOCOL)));
        assert_eq!(
            report.position,
            Some(Position {
                epoch: 2,
                ms: 1000,
                ended: false
            })
        );
    }

    #[test]
    fn transition_reports_keep_the_latest_epoch_and_successor() {
        let mut report = Reports::default();
        read_report("transition 2 3 10000 2100", &mut report);
        read_report("transition 2 2 1000 50", &mut report);
        read_report("transition 1 5 600 10", &mut report);
        assert_eq!(
            report.transition,
            Some(Transition {
                epoch: 2,
                id: 3,
                duration: 10_000,
                position: 2100
            })
        );
    }
}
