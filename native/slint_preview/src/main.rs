mod controls;
#[allow(dead_code)]
#[path = "../../lyric_editor/src/lyric_source.rs"]
mod lyric_source;
#[allow(dead_code)]
#[path = "../../lyric_editor/src/playback.rs"]
mod playback;
#[allow(dead_code)]
#[path = "../../lyric_editor/src/player_library.rs"]
mod player_library;
#[allow(dead_code)]
#[path = "../../lyric_editor/src/player_lyrics.rs"]
mod player_lyrics;
mod view;

use std::cell::RefCell;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use lrcplus_lyric_formats_v1::LyricDocument;
use lyric_source::{matching_lyrics, TimedSource};
use playback::{Phase, Playback};
use player_library::Library;
use player_lyrics::Lyrics;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use view::LyricView;

slint::include_modules!();

const SAMPLE: &str = concat!(
    "[format:LRCX]\n[version:1]\n[ti:Evening Train]\n",
    "[00:00.000]{夕暮|ゆうぐ}れの<00:01.800>{駅|えき}で<00:03.500>{待|ま}つ\n",
    "[00:05.000]{遠|とお}くに<00:06.800>{灯|とも}る<00:08.600>{街|まち}の<00:09.800>{明|あ}かり\n",
    "[00:11.000]{風|かぜ}が<00:12.800>{窓|まど}を<00:14.000>{叩|たた}く\n",
    "[00:16.000]{夜|よる}の<00:17.800>{電車|<00:17.800>で<00:18.300>ん<00:18.700><00:19.000>しゃ}が<00:19.600>{来|く}る\n",
    "[00:22.000]{星|ほし}の<00:23.800>{向|む}こうへ\n",
    "[00:27.000]{旅|たび}は<00:28.800>{続|つづ}く\n",
    "[00:32.000]{朝|あさ}が<00:33.800>{近|ちか}づく\n",
    "[00:37.000]{空|そら}が<00:38.800>{明|あ}るくなる\n",
);

#[derive(Default)]
struct PreviewClock {
    position: u64,
    started: Option<Instant>,
}

impl PreviewClock {
    fn position(&self, duration: u64, speed: u16) -> u64 {
        let elapsed = self.started.map_or(0, |start| {
            (start.elapsed().as_millis() * u128::from(speed) / 100) as u64
        });
        self.position.saturating_add(elapsed).min(duration)
    }
}

enum Transport {
    Preview(PreviewClock),
    Audio(Playback),
}

struct Player {
    transport: Transport,
    view: Option<LyricView>,
    duration: u64,
    library: Library,
    settings_path: Option<PathBuf>,
    import_job: Option<Receiver<player_library::Imported>>,
    settings_save_at: Option<Instant>,
    loop_start: Option<u64>,
    loop_end: Option<u64>,
}

fn track_name(path: &Path) -> SharedString {
    path.file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .as_ref()
        .into()
}

impl Player {
    fn import_path(&mut self, path: PathBuf, ui: &Preview) {
        let (send, receive) = mpsc::channel();
        let notice = match std::thread::Builder::new().spawn(move || {
            let _ = send.send(player_library::import(vec![path]));
        }) {
            Ok(_) => {
                self.import_job = Some(receive);
                String::new()
            }
            Err(error) => format!("Could not start the import. {error}"),
        };
        ui.set_queue_notice(notice.into());
    }

    fn poll_import(&mut self, ui: &Preview) {
        let Some(job) = &self.import_job else { return };
        let result = match job.try_recv() {
            Err(TryRecvError::Empty) => return,
            result => result,
        };
        self.import_job = None;
        let notice = match result {
            Ok(imported) if !imported.paths.is_empty() => {
                let notice = if imported.skipped > 0 {
                    format!(
                        "Skipped {} unavailable or unsupported entries.",
                        imported.skipped
                    )
                } else {
                    String::new()
                };
                self.replace_queue(imported.paths, None, ui);
                self.save_session().err().unwrap_or(notice)
            }
            Ok(imported) => imported
                .error
                .unwrap_or_else(|| "No supported audio files found.".into()),
            Err(_) => "The import stopped before it finished.".into(),
        };
        ui.set_queue_notice(notice.into());
    }

    fn replace_queue(&mut self, paths: Vec<PathBuf>, source: Option<TimedSource>, ui: &Preview) {
        self.library.clear_queue();
        self.library.add(paths);
        ui.set_query(SharedString::default());
        self.publish_queue("", ui);
        ui.invoke_reset_queue_scroll();
        self.open_track(0, source, false, ui);
    }

    fn save_session(&self) -> Result<(), String> {
        let path = self
            .settings_path
            .as_deref()
            .ok_or("Windows did not provide a local settings folder.")?;
        self.library.save_to(path)
    }

    fn publish_queue(&self, query: &str, ui: &Preview) {
        let query = query.trim().to_lowercase();
        ui.set_queue(ModelRc::new(VecModel::from(
            self.library
                .queue
                .iter()
                .enumerate()
                .filter(|(_, path)| {
                    query.is_empty() || path.to_string_lossy().to_lowercase().contains(&query)
                })
                .map(|(index, path)| QueueTrack {
                    title: track_name(path),
                    source_index: index as i32,
                })
                .collect::<Vec<_>>(),
        )));
    }

    fn show_lyrics(
        &mut self,
        lyrics: Option<Lyrics>,
        title: SharedString,
        notice: &str,
        ui: &Preview,
    ) {
        ui.set_track_title(
            lyrics
                .as_ref()
                .and_then(|lyrics| lyrics.title.as_deref())
                .map_or(title, SharedString::from),
        );
        ui.set_artist(
            lyrics
                .as_ref()
                .and_then(|lyrics| lyrics.artist.as_deref())
                .unwrap_or_default()
                .into(),
        );
        ui.set_active_group(-1);
        ui.set_active_row(0);
        ui.set_lyrics_notice(notice.into());
        self.view = lyrics.map(|lyrics| LyricView::new(lyrics, ui));
        if self.view.is_none() {
            ui.set_rows(ModelRc::default());
        }
        ui.invoke_reset_lyrics_scroll();
    }

    fn open_track(
        &mut self,
        index: usize,
        source: Option<TimedSource>,
        autoplay: bool,
        ui: &Preview,
    ) {
        let Some(path) = self.library.select(index) else {
            return;
        };
        if autoplay && ui.get_selected_track() == index as i32 {
            if let Transport::Audio(audio) = &mut self.transport {
                if audio.ready() {
                    if audio.phase != Phase::Playing {
                        audio.toggle();
                    }
                    self.prepare_next();
                    return;
                }
                if audio.phase == Phase::Loading {
                    return;
                }
            }
        }
        self.load_track_lyrics(index, &path, source, ui);
        let volume = self.effective_volume();
        // Drop the old audio worker before opening the next file.
        self.transport = Transport::Audio(Playback::default());
        if let Transport::Audio(audio) = &mut self.transport {
            audio.open(path, volume, self.library.speed, autoplay);
        }
    }

    fn load_track_lyrics(
        &mut self,
        index: usize,
        path: &Path,
        source: Option<TimedSource>,
        ui: &Preview,
    ) {
        let lyrics = match source {
            Some(source) => Ok(Some(source)),
            None => matching_lyrics(path)
                .and_then(|sidecar| sidecar.as_deref().map(TimedSource::load).transpose()),
        };
        let (lyrics, notice) = match lyrics {
            Ok(Some(source)) => {
                let lyrics = Lyrics::from_source(source);
                if lyrics.lines.is_empty() {
                    (None, "The lyrics file has no timed lines.".into())
                } else {
                    (Some(lyrics), String::new())
                }
            }
            Ok(None) => (None, "No matching .lrcx or .lrc file.".into()),
            Err(error) => (None, error),
        };
        self.clear_loop(ui);
        self.show_lyrics(lyrics, track_name(path), &notice, ui);
        ui.set_selected_track(index as i32);
        self.sync_modes(ui);
    }

    fn seek(&mut self, position: u64) {
        match &mut self.transport {
            Transport::Preview(clock) => {
                clock.position = position.min(self.duration);
                clock.started = clock.started.map(|_| Instant::now());
            }
            Transport::Audio(audio) => audio.seek(position),
        }
        self.prepare_next();
    }

    fn toggle(&mut self) {
        match &mut self.transport {
            Transport::Preview(clock) => {
                clock.position = clock.position(self.duration, self.library.speed);
                clock.started = if clock.started.is_some() {
                    None
                } else {
                    if clock.position == self.duration {
                        clock.position = 0;
                    }
                    Some(Instant::now())
                };
            }
            Transport::Audio(audio) => audio.toggle(),
        }
        self.prepare_next();
    }

    fn update(&mut self, ui: &Preview) -> bool {
        self.poll_import(ui);
        self.poll_audio(ui);
        if self
            .settings_save_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.flush_settings(ui);
        }
        let (position, playing, ready, poll, status) = match &mut self.transport {
            Transport::Preview(clock) => {
                let position = clock.position(self.duration, self.library.speed);
                if position == self.duration {
                    clock.position = position;
                    clock.started = None;
                }
                let playing = clock.started.is_some();
                let has_demo = self.duration > 0;
                let status = if has_demo { "Silent preview" } else { "" };
                (position, playing, has_demo, playing, status)
            }
            Transport::Audio(audio) => {
                self.duration = audio.duration;
                let playing = audio.phase == Phase::Playing;
                let status = match audio.phase {
                    Phase::Loading => "Loading audio…",
                    Phase::Failed => &audio.error,
                    _ => "Audio playback",
                };
                // Keep polling a paused helper so async seek reports and errors are received.
                (
                    audio.position,
                    playing,
                    audio.ready(),
                    audio.phase != Phase::Failed,
                    status,
                )
            }
        };
        ui.set_status(
            if self.import_job.is_some() {
                "Importing tracks…"
            } else {
                status
            }
            .into(),
        );
        ui.set_importing(self.import_job.is_some());
        ui.set_playing(playing);
        ui.set_ready(ready);
        ui.set_loop_available(
            matches!(&self.transport, Transport::Audio(audio) if audio.seekable()),
        );
        ui.set_duration_seconds((self.duration as f64 / 1000.0) as f32);
        if !ui.get_scrubbing() {
            ui.set_position_seconds((position as f64 / 1000.0) as f32);
        }
        if let Some(view) = &self.view {
            view.update(position, ui);
        }
        poll || self.import_job.is_some() || self.settings_save_at.is_some()
    }

    fn interval(&self) -> Duration {
        match &self.transport {
            Transport::Audio(audio) if matches!(audio.phase, Phase::Paused | Phase::Ended) => {
                Duration::from_millis(150)
            }
            _ => Duration::from_millis(29),
        }
    }
}

fn refresh(player: &RefCell<Player>, ui: &Preview, timer: &Timer) {
    let mut player = player.borrow_mut();
    if player.update(ui) {
        let interval = player.interval();
        if timer.interval() != interval {
            timer.set_interval(interval);
        }
        if !timer.running() {
            timer.restart();
        }
    } else {
        timer.stop();
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let input = args.next().map(PathBuf::from);
    let second = args.next().map(PathBuf::from);
    if input
        .as_deref()
        .is_some_and(|path| path == std::path::Path::new("--help"))
    {
        println!("lrcplus-slint-preview [--demo | folder | playlist.m3u8 | audio | lyrics.lrc[x] [audio]]");
        return Ok(());
    }
    if args.next().is_some() {
        return Err("Usage: lrcplus-slint-preview [--demo | folder | playlist.m3u8 | audio | lyrics.lrc[x] [audio]]".into());
    }
    let restore = input.is_none();
    let (source, audio, import) = match input {
        Some(path) if path == Path::new("--demo") && second.is_none() => (None, None, None),
        Some(path) if second.is_none() && (path.is_dir() || player_library::is_playlist(&path)) => {
            (None, None, Some(path))
        }
        Some(path)
            if path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("lrc") || ext.eq_ignore_ascii_case("lrcx")
            }) =>
        {
            (Some(TimedSource::load(&path)?), second, None)
        }
        Some(path) if second.is_none() => (None, Some(path), None),
        Some(_) => return Err("Pass the lyrics file before the audio file.".into()),
        None => (None, None, None),
    };

    let ui = Preview::new()?;
    let settings_path = std::env::var_os("LOCALAPPDATA").map(|folder| {
        PathBuf::from(folder)
            .join("LRCPlus")
            .join("slint-player.json")
    });
    let (library, notice) = settings_path
        .as_deref()
        .map_or_else(|| (Library::default(), None), Library::load_from);
    if let Some(notice) = notice {
        ui.set_queue_notice(notice.into());
    }
    let mut player = Player {
        transport: Transport::Preview(PreviewClock::default()),
        view: None,
        duration: 0,
        library,
        settings_path,
        import_job: None,
        settings_save_at: None,
        loop_start: None,
        loop_end: None,
    };
    ui.set_volume(f32::from(player.library.volume));
    ui.set_speed(f32::from(player.library.speed));
    ui.set_crossfade(player.library.crossfade_ms as f32 / 1000.0);
    player.sync_modes(&ui);
    if let Some(path) = audio {
        let path = std::path::absolute(path)?;
        if !path.is_file() {
            return Err(format!("Audio file not found. {}", path.display()).into());
        }
        player.replace_queue(vec![path], source, &ui);
        if let Err(error) = player.save_session() {
            ui.set_queue_notice(error.into());
        }
    } else if let Some(path) = import {
        ui.set_lyrics_notice("Select a track to view lyrics.".into());
        player.import_path(path, &ui);
    } else if restore && !player.library.queue.is_empty() {
        player.publish_queue("", &ui);
        player.open_track(player.library.current.unwrap_or(0), None, false, &ui);
    } else {
        player.publish_queue("", &ui);
        let source = match source {
            Some(source) => source,
            None => TimedSource {
                text: SAMPLE.into(),
                document: LyricDocument::parse_lrcx(SAMPLE, false)
                    .ok_or("Invalid preview sample")?,
            },
        };
        let lyrics = Lyrics::from_source(source);
        let last = lyrics
            .lines
            .last()
            .ok_or("The lyrics file has no timed lines.")?;
        player.duration =
            ((last.start * 1000.0 + lyrics.offset).max(0.0) as u64).saturating_add(5000);
        player.show_lyrics(Some(lyrics), "Untitled lyrics".into(), "", &ui);
    }
    let player = Rc::new(RefCell::new(player));
    let timer = Rc::new(Timer::default());

    {
        let (player, ui, weak_timer) = (player.clone(), ui.as_weak(), Rc::downgrade(&timer));
        timer.start(TimerMode::Repeated, Duration::from_millis(29), move || {
            if let (Some(ui), Some(timer)) = (ui.upgrade(), weak_timer.upgrade()) {
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_open_folder(move || {
            let Some(ui) = weak_ui.upgrade() else { return };
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Open Music Folder")
                .set_parent(&ui.window().window_handle())
                .pick_folder()
            {
                player.borrow_mut().import_path(folder, &ui);
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_open_playlist(move || {
            let Some(ui) = weak_ui.upgrade() else { return };
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Open Playlist")
                .add_filter("M3U playlists", &["m3u", "m3u8"])
                .set_parent(&ui.window().window_handle())
                .pick_file()
            {
                player.borrow_mut().import_path(path, &ui);
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui) = (player.clone(), ui.as_weak());
        ui.on_filter_queue(move |query| {
            if let Some(ui) = weak_ui.upgrade() {
                player.borrow().publish_queue(query.as_str(), &ui);
                ui.invoke_reset_queue_scroll();
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_select_track(move |row| {
            if let (Some(ui), Ok(row)) = (weak_ui.upgrade(), usize::try_from(row)) {
                {
                    let mut player = player.borrow_mut();
                    let previous = player.library.current;
                    player.open_track(row, None, true, &ui);
                    if previous != player.library.current {
                        if let Err(error) = player.save_session() {
                            ui.set_queue_notice(error.into());
                        }
                    }
                }
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_playback_action(move |action| {
            if let Some(ui) = weak_ui.upgrade() {
                player.borrow_mut().apply_action(action, &ui);
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_playback_value(move |setting, value| {
            if let Some(ui) = weak_ui.upgrade() {
                player.borrow_mut().apply_value(setting, value, &ui);
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_toggle_playback(move || {
            if let Some(ui) = weak_ui.upgrade() {
                player.borrow_mut().toggle();
                refresh(&player, &ui, &timer);
            }
        });
    }
    {
        let (player, weak_ui, timer) = (player.clone(), ui.as_weak(), timer.clone());
        ui.on_seek(move |seconds| {
            if let Some(ui) = weak_ui.upgrade() {
                player
                    .borrow_mut()
                    .seek((f64::from(seconds) * 1000.0).round() as u64);
                refresh(&player, &ui, &timer);
            }
        });
    }
    refresh(&player, &ui, &timer);
    ui.run()?;
    player.borrow_mut().flush_settings(&ui);
    Ok(())
}
