use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Button, Color32, FontData, FontDefinitions, FontFamily, FontId, Id, Key, Layout,
    Modifiers, RichText, TextWrapMode, Ui,
};

use crate::playback::Phase;
use crate::player_library::{self, Repeat, View, AUDIO_EXTENSIONS};
use crate::player_lyrics::Lyrics;
use crate::player_renderer::{self, Display, BOLD_FAMILY};
use crate::player_state::State;

const TITLE: &str = "LRCPlus";
const TRACK_SEARCH: &str = "track search";

enum Action {
    Open(bool),
    AddFolder,
    Export,
    OpenLyrics,
    ReloadLyrics,
    EditLyrics,
    Pick(usize),
    View(View),
    PlaySelected,
    Favorite,
    Move(isize),
    Remove,
    ClearQueue,
    Play,
    Stop,
    Adjacent(bool),
    Repeat(Repeat),
    Shuffle,
    Mute,
    Gapless,
    Seek(u64),
    LoopA,
    LoopB,
    ClearLoop,
    Translations,
    Readings,
    Settings(Setting),
}

enum Setting {
    Speed(u16),
    Crossfade(u32),
    Equalizer { enabled: bool, bands: [i8; 3] },
    Sleep(u64),
    LyricDelay(i32),
}

impl Setting {
    fn title(&self) -> &str {
        match self {
            Self::Speed(_) => "Playback speed",
            Self::Crossfade(_) => "Crossfade",
            Self::Equalizer { .. } => "Equalizer",
            Self::Sleep(_) => "Sleep timer",
            Self::LyricDelay(_) => "Lyric delay",
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        ui.spacing_mut().slider_width = 220.0;
        match self {
            Self::Speed(speed) => {
                ui.add(egui::Slider::new(speed, 25..=200).suffix("%"));
            }
            Self::Crossfade(milliseconds) => {
                ui.add(egui::Slider::new(milliseconds, 0..=10_000).suffix(" ms"));
                ui.weak("Applies at 100% speed. Zero gives gapless playback.");
            }
            Self::Equalizer { enabled, bands } => {
                ui.checkbox(enabled, "Enable equalizer");
                ui.add_enabled_ui(*enabled, |ui| {
                    for (name, gain) in ["Bass", "Midrange", "Treble"].into_iter().zip(bands) {
                        ui.add(egui::Slider::new(gain, -12..=12).suffix(" dB").text(name));
                    }
                });
            }
            Self::Sleep(minutes) => {
                ui.add(egui::Slider::new(minutes, 0..=1440).suffix(" min"));
                ui.weak("Set to zero to cancel the timer.");
            }
            Self::LyricDelay(delay) => {
                ui.add(egui::DragValue::new(delay).speed(10).suffix(" ms"));
                ui.weak("Positive values delay the lyrics. Negative values advance them.");
            }
        }
    }
}

struct Player {
    state: State,
    query: String,
    visible_tracks: Vec<usize>,
    selected: Option<usize>,
    settings: Option<Setting>,
    title: String,
    picker: Option<Receiver<PickedFiles>>,
    scan_fonts: bool,
    korean_font_checked: bool,
    chinese_fonts_checked: usize,
}

struct PickedFiles {
    action: Action,
    paths: Vec<PathBuf>,
    track: Option<PathBuf>,
}

impl Player {
    fn new(context: &egui::Context, paths: Vec<PathBuf>) -> Self {
        install_fonts(context);
        context.all_styles_mut(|style| {
            style.spacing.interact_size.y = 24.0;
            style.spacing.button_padding = egui::vec2(8.0, 3.0);
            style
                .text_styles
                .insert(egui::TextStyle::Body, FontId::proportional(14.0));
            style
                .text_styles
                .insert(egui::TextStyle::Button, FontId::proportional(14.0));
        });
        let mut state = State::default();
        if paths.is_empty() {
            if let Some(row) = state.library.current {
                state.load_row(row, false);
            }
        } else {
            state.import(paths, true);
        }
        let selected = state.library.current;
        let mut player = Self {
            state,
            query: String::new(),
            visible_tracks: Vec::new(),
            selected,
            settings: None,
            title: TITLE.into(),
            picker: None,
            scan_fonts: true,
            korean_font_checked: false,
            chinese_fonts_checked: 0,
        };
        player.filter_tracks();
        player
    }

    fn filter_tracks(&mut self) {
        self.visible_tracks.clear();
        let query = self.query.trim().to_lowercase();
        self.visible_tracks.extend(
            self.state
                .library
                .rows(self.state.view)
                .iter()
                .enumerate()
                .filter_map(|(row, path)| {
                    (query.is_empty() || path.to_string_lossy().to_lowercase().contains(&query))
                        .then_some(row)
                }),
        );
        self.selected = self
            .selected
            .filter(|row| self.visible_tracks.binary_search(row).is_ok());
    }

    fn sync_selection(&mut self) {
        if self.state.view == View::Queue {
            self.selected = self.state.library.current;
        }
        self.filter_tracks();
        self.scan_fonts = true;
    }

    fn check_fonts(&mut self, ctx: &egui::Context) {
        const CHINESE_FONTS: [(&str, &str); 2] = [("YaHei", "msyh.ttc"), ("JhengHei", "msjh.ttc")];
        self.scan_fonts = false;
        let check_hangul = !self.korean_font_checked;
        let check_han = self.chinese_fonts_checked < CHINESE_FONTS.len();
        if !check_hangul && !check_han {
            return;
        }
        let names = self
            .state
            .library
            .rows(self.state.view)
            .iter()
            .filter_map(|path| path.file_stem()?.to_str());
        let lyrics = self.lyrics().into_iter().flat_map(|lyrics| {
            lyrics
                .title
                .as_deref()
                .into_iter()
                .chain(lyrics.artist.as_deref())
                .chain(lyrics.lines.iter().flat_map(|group| {
                    group.visible(true).flat_map(|row| {
                        std::iter::once(row.text.as_str())
                            .chain(row.readings.iter().map(|reading| reading.text.as_str()))
                    })
                }))
        });
        let (mut hangul, mut han) = (false, false);
        ctx.fonts_mut(|fonts| {
            let font = FontId::proportional(15.0);
            for ch in names.chain(lyrics).flat_map(str::chars) {
                match ch {
                    '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7ff}'
                        if check_hangul && !hangul =>
                    {
                        hangul = !fonts.has_glyph(&font, ch);
                    }
                    '\u{3400}'..='\u{9fff}'
                    | '\u{f900}'..='\u{faff}'
                    | '\u{20000}'..='\u{323af}'
                        if check_han && !han =>
                    {
                        han = !fonts.has_glyph(&font, ch);
                    }
                    _ => {}
                }
                if (!check_hangul || hangul) && (!check_han || han) {
                    break;
                }
            }
        });
        if hangul {
            self.korean_font_checked = true;
            add_windows_font(ctx, "Malgun Gothic", "malgun.ttf");
        }
        if han {
            let (name, file) = CHINESE_FONTS[self.chinese_fonts_checked];
            self.chinese_fonts_checked += 1;
            add_windows_font(ctx, name, file);
            self.scan_fonts = self.chinese_fonts_checked < CHINESE_FONTS.len();
        }
    }

    fn lyrics(&self) -> Option<&Lyrics> {
        self.state.lyrics.as_ref().ok()?.as_ref()
    }

    fn song(&self) -> String {
        self.lyrics()
            .and_then(|lyrics| lyrics.title.clone())
            .or_else(|| self.state.playback.path.as_deref().map(track_name))
            .unwrap_or_else(|| "No audio open".into())
    }

    fn selected_path(&self) -> Option<&PathBuf> {
        self.selected
            .and_then(|row| self.state.library.rows(self.state.view).get(row))
    }

    fn favorite_target(&self) -> Option<&PathBuf> {
        self.selected_path().or(self.state.playback.path.as_ref())
    }

    fn status(&self) -> &str {
        match self.state.playback.phase {
            Phase::Failed => &self.state.playback.error,
            _ if !self.state.notice.is_empty() => &self.state.notice,
            Phase::Empty => "",
            Phase::Loading => "Loading audio…",
            Phase::Playing => "Playing",
            Phase::Paused => "Paused",
            Phase::Ended => "Track ended",
        }
    }

    fn menu(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let playing = self.state.playback.phase == Phase::Playing;
        let seekable = self.state.playback.seekable();
        let has_track = self.state.playback.path.is_some();
        let library = &self.state.library;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                item(
                    ui,
                    actions,
                    "Open audio or playlist…",
                    "Ctrl+O",
                    true,
                    Action::Open(true),
                );
                item(
                    ui,
                    actions,
                    "Add files to queue…",
                    "Ctrl+Shift+O",
                    true,
                    Action::Open(false),
                );
                item(
                    ui,
                    actions,
                    "Add music folder…",
                    "",
                    true,
                    Action::AddFolder,
                );
                item(
                    ui,
                    actions,
                    "Export queue…",
                    "",
                    !library.queue.is_empty(),
                    Action::Export,
                );
            });
            ui.menu_button("Playback", |ui| {
                item(
                    ui,
                    actions,
                    if playing { "Pause" } else { "Play" },
                    "Space",
                    self.state.playback.ready(),
                    Action::Play,
                );
                item(ui, actions, "Stop", "", has_track, Action::Stop);
                item(
                    ui,
                    actions,
                    "Previous track",
                    "Ctrl+←",
                    has_track || !library.queue.is_empty(),
                    Action::Adjacent(false),
                );
                item(
                    ui,
                    actions,
                    "Next track",
                    "Ctrl+→",
                    library.adjacent(true, false).is_some(),
                    Action::Adjacent(true),
                );
                item(
                    ui,
                    actions,
                    if library.muted { "Unmute" } else { "Mute" },
                    "Ctrl+M",
                    true,
                    Action::Mute,
                );
                ui.separator();
                item(
                    ui,
                    actions,
                    "Playback speed…",
                    "",
                    true,
                    Action::Settings(Setting::Speed(library.speed)),
                );
                toggle_item(ui, actions, "Shuffle", library.shuffle, Action::Shuffle);
                ui.menu_button("Repeat", |ui| {
                    for (label, repeat) in [
                        ("Off", Repeat::Off),
                        ("Queue", Repeat::All),
                        ("Track", Repeat::Track),
                    ] {
                        toggle_item(
                            ui,
                            actions,
                            label,
                            library.repeat == repeat,
                            Action::Repeat(repeat),
                        );
                    }
                });
                toggle_item(
                    ui,
                    actions,
                    "Gapless playback",
                    library.gapless,
                    Action::Gapless,
                );
                item(
                    ui,
                    actions,
                    "Crossfade…",
                    "",
                    true,
                    Action::Settings(Setting::Crossfade(library.crossfade_ms)),
                );
                item(
                    ui,
                    actions,
                    "Equalizer…",
                    "",
                    true,
                    Action::Settings(Setting::Equalizer {
                        enabled: library.equalizer.is_some(),
                        bands: library.equalizer.unwrap_or_default(),
                    }),
                );
                ui.separator();
                item(
                    ui,
                    actions,
                    "Set A–B loop start",
                    "Ctrl+[",
                    seekable,
                    Action::LoopA,
                );
                item(
                    ui,
                    actions,
                    "Set A–B loop end",
                    "Ctrl+]",
                    seekable,
                    Action::LoopB,
                );
                item(
                    ui,
                    actions,
                    "Clear A–B loop",
                    "",
                    self.state.ab_loop.start.is_some(),
                    Action::ClearLoop,
                );
                let remaining = self.state.sleep_until.map_or(30, |deadline| {
                    deadline
                        .saturating_duration_since(Instant::now())
                        .as_secs()
                        .div_ceil(60)
                });
                item(
                    ui,
                    actions,
                    "Sleep timer…",
                    "",
                    true,
                    Action::Settings(Setting::Sleep(remaining)),
                );
            });
            ui.menu_button("Queue", |ui| {
                let selected = self.selected_path().is_some();
                let queue_selection = selected && self.state.view == View::Queue;
                item(
                    ui,
                    actions,
                    "Play selected",
                    "Enter",
                    selected,
                    Action::PlaySelected,
                );
                item(
                    ui,
                    actions,
                    self.favorite_label(),
                    "",
                    self.favorite_target().is_some(),
                    Action::Favorite,
                );
                item(
                    ui,
                    actions,
                    "Move selected up",
                    "",
                    queue_selection,
                    Action::Move(-1),
                );
                item(
                    ui,
                    actions,
                    "Move selected down",
                    "",
                    queue_selection,
                    Action::Move(1),
                );
                item(
                    ui,
                    actions,
                    "Remove selected",
                    "Delete",
                    queue_selection,
                    Action::Remove,
                );
                item(
                    ui,
                    actions,
                    "Clear queue",
                    "",
                    !library.queue.is_empty(),
                    Action::ClearQueue,
                );
            });
            ui.menu_button("Lyrics", |ui| {
                item(
                    ui,
                    actions,
                    "Open lyrics…",
                    "Ctrl+L",
                    has_track,
                    Action::OpenLyrics,
                );
                item(
                    ui,
                    actions,
                    "Reload lyrics",
                    "F5",
                    has_track,
                    Action::ReloadLyrics,
                );
                item(
                    ui,
                    actions,
                    "Edit lyrics",
                    "Ctrl+E",
                    has_track,
                    Action::EditLyrics,
                );
                item(
                    ui,
                    actions,
                    "Lyric delay…",
                    "",
                    has_track,
                    Action::Settings(Setting::LyricDelay(self.state.lyric_offset)),
                );
                ui.separator();
                toggle_item(
                    ui,
                    actions,
                    "Show translations",
                    library.translations,
                    Action::Translations,
                );
                toggle_item(
                    ui,
                    actions,
                    "Show readings",
                    library.readings,
                    Action::Readings,
                );
            });
        });
    }

    fn favorite_label(&self) -> &'static str {
        if self
            .favorite_target()
            .is_some_and(|path| self.state.library.favorite(path))
        {
            "Unfavorite"
        } else {
            "Favorite"
        }
    }

    fn library(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            for (title, view) in [
                ("Queue", View::Queue),
                ("Library", View::Library),
                ("Favorites", View::Favorites),
            ] {
                if ui
                    .selectable_label(self.state.view == view, title)
                    .clicked()
                {
                    actions.push(Action::View(view));
                }
            }
        });
        ui.add_space(6.0);
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.query)
                    .id(Id::new(TRACK_SEARCH))
                    .hint_text("Search tracks")
                    .desired_width(f32::INFINITY),
            )
            .changed()
        {
            self.filter_tracks();
        }
        ui.add_space(4.0);
        let height = (ui.available_height() - 38.0).max(75.0);
        let items = self.state.library.rows(self.state.view);
        if self.visible_tracks.is_empty() {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), height),
                Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| {
                    ui.weak(if !self.query.trim().is_empty() {
                        "No matching tracks"
                    } else {
                        match self.state.view {
                            View::Queue => "Queue is empty",
                            View::Library => "No tracks in the library",
                            View::Favorites => "No favorites yet",
                        }
                    });
                },
            );
        } else {
            egui::ScrollArea::vertical()
                .id_salt(("tracks", self.state.view as u8))
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false])
                .show_rows(ui, 31.0, self.visible_tracks.len(), |ui, range| {
                    for &row in &self.visible_tracks[range] {
                        let path = &items[row];
                        let playing = self.state.view == View::Queue
                            && self.state.library.current == Some(row);
                        let title = track_name(path);
                        let text = if playing {
                            format!("▶  {title}")
                        } else {
                            title
                        };
                        let response = ui
                            .push_id(row, |ui| {
                                ui.add_sized(
                                    [ui.available_width(), 31.0],
                                    Button::selectable(
                                        self.selected == Some(row),
                                        (text, egui::Atom::grow()),
                                    )
                                    .wrap_mode(TextWrapMode::Truncate),
                                )
                                .on_hover_text(path.to_string_lossy())
                            })
                            .inner;
                        if response.clicked() {
                            actions.push(Action::Pick(row));
                        }
                        if response.double_clicked() {
                            actions.extend([Action::Pick(row), Action::PlaySelected]);
                        }
                        response.context_menu(|ui| {
                            let favorite = if self.state.library.favorite(path) {
                                "Unfavorite"
                            } else {
                                "Favorite"
                            };
                            for (label, action) in
                                [("Play", Action::PlaySelected), (favorite, Action::Favorite)]
                            {
                                if ui.button(label).clicked() {
                                    actions.extend([Action::Pick(row), action]);
                                    ui.close();
                                }
                            }
                            if self.state.view == View::Queue
                                && ui.button("Remove from queue").clicked()
                            {
                                actions.extend([Action::Pick(row), Action::Remove]);
                                ui.close();
                            }
                        });
                    }
                });
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (label, enabled, action) in [
                ("Add…", true, Action::Open(false)),
                (
                    "Play selected",
                    self.selected_path().is_some(),
                    Action::PlaySelected,
                ),
                (
                    self.favorite_label(),
                    self.favorite_target().is_some(),
                    Action::Favorite,
                ),
            ] {
                if ui.add_enabled(enabled, Button::new(label)).clicked() {
                    actions.push(action);
                }
            }
        });
    }

    fn transport(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let mut position = self.state.scrubbing.unwrap_or(self.state.playback.position);
        let duration = self.state.playback.duration;
        ui.horizontal(|ui| {
            ui.monospace(clock(position));
            ui.spacing_mut().slider_width = (ui.available_width() - 91.0).max(50.0);
            let slider = ui.add_enabled(
                self.state.playback.seekable(),
                egui::Slider::new(&mut position, 0..=duration.max(1))
                    .show_value(false)
                    .trailing_fill(true),
            );
            if slider.changed() {
                if slider.is_pointer_button_down_on() {
                    self.state.scrubbing = Some(position);
                } else {
                    self.state.scrubbing = None;
                    actions.push(Action::Seek(position));
                }
            }
            if let Some(position) = self.state.scrubbing {
                if slider.drag_stopped() || !ui.input(|input| input.pointer.primary_down()) {
                    actions.push(Action::Seek(position));
                }
            }
            ui.monospace(clock(duration));
        });
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let ready = self.state.playback.ready();
            let playing = self.state.playback.phase == Phase::Playing;
            for (label, enabled, action) in [
                (
                    "Previous",
                    ready || self.state.library.adjacent(false, false).is_some(),
                    Action::Adjacent(false),
                ),
                (if playing { "Pause" } else { "Play" }, ready, Action::Play),
                (
                    "Next",
                    self.state.library.adjacent(true, false).is_some(),
                    Action::Adjacent(true),
                ),
                ("Stop", ready, Action::Stop),
            ] {
                if ui
                    .add_enabled(enabled, Button::new(label).min_size(egui::vec2(50.0, 24.0)))
                    .clicked()
                {
                    actions.push(action);
                }
            }
            if ui
                .button(format!("{}%", self.state.library.speed))
                .on_hover_text("Playback speed")
                .clicked()
            {
                actions.push(Action::Settings(Setting::Speed(self.state.library.speed)));
            }
            let status = self.status().to_owned();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().slider_width = 92.0;
                let volume = format!("Volume {}%", self.state.library.volume);
                if ui
                    .add(
                        egui::Slider::new(&mut self.state.library.volume, 0..=100)
                            .show_value(false)
                            .trailing_fill(true),
                    )
                    .on_hover_text(&volume)
                    .changed()
                {
                    self.state.library.muted = false;
                    self.state.playback.set_volume(self.state.volume());
                    self.state.changed();
                }
                if ui
                    .button(if self.state.library.muted {
                        "Unmute"
                    } else {
                        "Mute"
                    })
                    .clicked()
                {
                    actions.push(Action::Mute);
                }
                ui.add(egui::Label::new(RichText::new(&status).weak()).truncate())
                    .on_hover_text(status);
            });
        });
    }

    fn stage(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            if ui.button("Open…").clicked() {
                actions.push(Action::Open(true));
            }
            if ui
                .add_enabled(
                    self.state.playback.path.is_some(),
                    Button::new("Edit lyrics"),
                )
                .clicked()
            {
                actions.push(Action::EditLyrics);
            }
        });
        ui.add_space(12.0);
        ui.add(egui::Label::new(RichText::new(self.song()).size(25.0).strong()).truncate());
        let artist = self
            .lyrics()
            .and_then(|lyrics| lyrics.artist.as_deref())
            .or_else(|| self.state.playback.path.as_deref()?.file_name()?.to_str());
        let source = self
            .state
            .lyric_path
            .as_deref()
            .and_then(|path| path.file_name());
        if artist.is_some() || source.is_some() {
            ui.horizontal(|ui| {
                if let Some(artist) = artist {
                    ui.add(egui::Label::new(RichText::new(artist).weak()).truncate());
                }
                if let Some(source) = source {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(source.to_string_lossy()).weak())
                                .truncate(),
                        );
                    });
                }
            });
        }
        ui.add_space(9.0);
        let (fill, ink, muted) = if ui.visuals().dark_mode {
            (
                Color32::from_rgb(26, 34, 53),
                Color32::from_rgb(244, 246, 252),
                Color32::from_rgb(171, 184, 210),
            )
        } else {
            (
                Color32::from_rgb(233, 239, 250),
                Color32::from_rgb(29, 42, 67),
                Color32::from_rgb(76, 91, 118),
            )
        };
        egui::Frame::new()
            .corner_radius(12.0)
            .inner_margin(18)
            .fill(fill)
            .show(ui, |ui| {
                ui.visuals_mut().override_text_color = Some(ink);
                ui.visuals_mut().weak_text_color = Some(muted);
                self.lyric_rows(ui, actions);
            });
    }

    fn lyric_rows(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let lyrics = self.lyrics();
        let message = match (&self.state.lyrics, &self.state.playback.path) {
            (_, None) => "Open an audio file to see lyrics",
            (Err(error), _) => error,
            (Ok(None), _) => "No matching lyrics",
            (Ok(Some(lyrics)), _) if lyrics.lines.is_empty() => "This file has no timed lyrics",
            _ => "Waiting for the first lyric",
        };
        let display = Display {
            lyrics,
            position: self.state.scrubbing.unwrap_or(self.state.playback.position),
            offset_ms: lyrics.map_or(0.0, |lyrics| self.state.offset(lyrics)),
            seekable: self.state.playback.seekable(),
            translations: self.state.library.translations,
            readings: self.state.library.readings,
            message,
        };
        if let Some(position) = player_renderer::show(ui, display) {
            actions.push(Action::Seek(position));
        }
    }

    fn pick_files(
        &mut self,
        action: Action,
        ctx: &egui::Context,
        frame: &eframe::Frame,
    ) -> Result<(), String> {
        if self.picker.is_some() {
            return Ok(());
        }
        let track = self.state.playback.path.clone();
        let directory = if matches!(action, Action::OpenLyrics) {
            self.state.lyric_path.as_deref().or(track.as_deref())
        } else {
            track.as_deref()
        };
        let dialog = track_dialog(frame, directory);
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let paths = match action {
                    Action::Open(_) => {
                        let mut extensions = AUDIO_EXTENSIONS.to_vec();
                        extensions.extend(["m3u", "m3u8"]);
                        dialog
                            .set_title("Choose audio files or playlists")
                            .add_filter("Audio and playlists", &extensions)
                            .add_filter("All files", &["*"])
                            .pick_files()
                            .unwrap_or_default()
                    }
                    Action::AddFolder => dialog
                        .set_title("Add a music folder")
                        .pick_folder()
                        .into_iter()
                        .collect(),
                    Action::Export => dialog
                        .set_title("Export queue")
                        .set_file_name("Queue.m3u8")
                        .add_filter("M3U playlist", &["m3u8"])
                        .save_file()
                        .into_iter()
                        .collect(),
                    Action::OpenLyrics => dialog
                        .set_title("Open timed lyrics")
                        .add_filter("Timed lyrics", &["lrcx", "lrc"])
                        .pick_file()
                        .into_iter()
                        .collect(),
                    _ => unreachable!("file picker action"),
                };
                let _ = send.send(PickedFiles {
                    action,
                    paths,
                    track,
                });
                ctx.request_repaint();
            })
            .map_err(|error| format!("Could not open the file dialog. {error}"))?;
        self.picker = Some(receive);
        Ok(())
    }

    fn poll_picker(&mut self) -> bool {
        let Some(picker) = &self.picker else {
            return false;
        };
        let PickedFiles {
            action,
            paths,
            track,
        } = match picker.try_recv() {
            Ok(selection) => selection,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.picker = None;
                self.state.notice = "The file dialog closed unexpectedly.".into();
                return false;
            }
        };
        self.picker = None;
        if paths.is_empty() {
            return false;
        }
        match action {
            Action::Open(replace) => self.state.import(paths, replace),
            Action::AddFolder => self.state.import(paths, false),
            Action::Export => {
                self.state.notice = player_library::export(&paths[0], &self.state.library.queue)
                    .err()
                    .unwrap_or_else(|| "Queue exported".into());
            }
            Action::OpenLyrics if track == self.state.playback.path => {
                self.state.manual_lyrics = paths.into_iter().next();
                self.state.lyric_offset = 0;
                self.state.reload_lyrics();
                return true;
            }
            Action::OpenLyrics => {
                self.state.notice =
                    "The track changed while the lyric file was being selected.".into();
            }
            _ => unreachable!("file picker action"),
        }
        false
    }

    fn command(
        &mut self,
        action: Action,
        ctx: &egui::Context,
        frame: &eframe::Frame,
    ) -> Result<(), String> {
        match action {
            Action::Open(_) | Action::AddFolder | Action::Export | Action::OpenLyrics => {
                return self.pick_files(action, ctx, frame);
            }
            Action::ReloadLyrics => {
                self.state.reload_lyrics();
                self.scan_fonts = true;
            }
            Action::EditLyrics => self.state.edit_lyrics()?,
            Action::Pick(row) => {
                self.selected = Some(row);
                return Ok(());
            }
            Action::View(view) => {
                self.state.view = view;
                self.selected = None;
                self.sync_selection();
                return Ok(());
            }
            Action::PlaySelected => {
                if let Some(row) = self.selected {
                    let row = if self.state.view == View::Queue {
                        row
                    } else if let Some(path) = self.selected_path().cloned() {
                        self.state.library.add(vec![path])
                    } else {
                        return Ok(());
                    };
                    self.state.notice.clear();
                    self.state.load_row(row, true);
                    self.state.view = View::Queue;
                    self.sync_selection();
                }
            }
            Action::Favorite => {
                if let Some(path) = self.favorite_target().cloned() {
                    self.state.library.toggle_favorite(path);
                    self.state.changed();
                    if self.state.view == View::Favorites {
                        self.selected = None;
                        self.filter_tracks();
                    }
                }
            }
            Action::Move(delta) if self.state.view == View::Queue => {
                if let Some(row) = self.selected {
                    self.selected = self.state.library.move_row(row, delta).or(Some(row));
                    self.state.changed();
                    self.filter_tracks();
                }
            }
            Action::Remove if self.state.view == View::Queue => {
                if let Some(row) = self.selected {
                    self.state.library.remove(row);
                    self.selected = self
                        .state
                        .library
                        .queue
                        .len()
                        .checked_sub(1)
                        .map(|last| row.min(last));
                    self.state.changed();
                    self.filter_tracks();
                }
            }
            Action::ClearQueue => {
                self.state.library.clear_queue();
                self.state.changed();
                self.selected = None;
                self.filter_tracks();
            }
            Action::Play => {
                self.state.notice.clear();
                self.state.playback.toggle();
            }
            Action::Stop => {
                self.state.notice.clear();
                self.state.playback.pause();
                self.state.seek(0);
            }
            Action::Adjacent(forward) => {
                self.state.notice.clear();
                if !forward
                    && (self.state.playback.position > 3000
                        || self.state.library.adjacent(false, false).is_none())
                {
                    self.state.seek(0);
                } else if self.state.adjacent(forward, false) {
                    self.sync_selection();
                }
            }
            Action::Repeat(repeat) => {
                self.state.library.repeat = repeat;
                self.state.changed();
            }
            Action::Shuffle => {
                self.state.library.toggle_shuffle();
                self.state.changed();
            }
            Action::Mute => {
                self.state.library.muted = !self.state.library.muted;
                self.state.playback.set_volume(self.state.volume());
                self.state.changed();
            }
            Action::Gapless => {
                self.state.library.gapless = !self.state.library.gapless;
                self.state.changed();
            }
            Action::Seek(position) => self.state.seek(position),
            Action::LoopA if self.state.playback.seekable() => {
                let position = self.state.scrubbing.unwrap_or(self.state.playback.position);
                self.state.ab_loop = crate::player_state::Loop {
                    start: Some(position),
                    end: None,
                };
                self.state.notice = format!("Loop A  {}", clock(position));
            }
            Action::LoopB if self.state.playback.seekable() => {
                let position = self.state.scrubbing.unwrap_or(self.state.playback.position);
                let start = self.state.ab_loop.start.ok_or("Set loop point A first.")?;
                if position.saturating_sub(start) < 100 {
                    return Err("Set point B at least 100 ms after point A.".into());
                }
                self.state.ab_loop.end = Some(position);
                self.state.seek(start);
                self.state.notice = format!("Loop  {} – {}", clock(start), clock(position));
            }
            Action::ClearLoop => {
                self.state.ab_loop = Default::default();
                self.state.notice.clear();
            }
            Action::Translations => {
                self.state.library.translations = !self.state.library.translations;
                self.state.changed();
            }
            Action::Readings => {
                self.state.library.readings = !self.state.library.readings;
                self.state.changed();
            }
            Action::Settings(setting) => self.settings = Some(setting),
            _ => {}
        }
        self.state.prepare_next();
        Ok(())
    }

    fn preferences(&mut self, ctx: &egui::Context) {
        let Some(setting) = &mut self.settings else {
            return;
        };
        let response = egui::Modal::new(Id::new("player preference")).show(ctx, |ui| {
            ui.set_min_width(310.0);
            ui.heading(setting.title());
            ui.add_space(6.0);
            setting.controls(ui);
            ui.add_space(8.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let apply = ui.button("Apply").clicked();
                let cancel = ui.button("Cancel").clicked();
                (apply, cancel)
            })
            .inner
        });
        if response.inner.0 {
            match self.settings.take().unwrap() {
                Setting::Speed(speed) => {
                    self.state.library.speed = speed;
                    self.state.playback.set_speed(speed);
                    self.state.changed();
                }
                Setting::Crossfade(milliseconds) => {
                    self.state.library.crossfade_ms = milliseconds;
                    if milliseconds > 0 {
                        self.state.library.gapless = true;
                    }
                    self.state.changed();
                }
                Setting::Equalizer { enabled, bands } => {
                    self.state.library.equalizer = enabled.then_some(bands);
                    self.state
                        .playback
                        .set_equalizer(self.state.library.equalizer);
                    self.state.changed();
                }
                Setting::Sleep(minutes) => {
                    self.state.sleep_until =
                        (minutes > 0).then(|| Instant::now() + Duration::from_secs(minutes * 60));
                    self.state.notice = if minutes == 0 {
                        "Sleep timer cancelled".into()
                    } else {
                        format!("Sleep timer  ·  {minutes} min")
                    };
                }
                Setting::LyricDelay(delay) => self.state.lyric_offset = delay,
            }
            self.state.prepare_next();
        } else if response.inner.1 || response.should_close() {
            self.settings = None;
        }
    }

    fn shortcuts(&self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if self.settings.is_some() || self.picker.is_some() || egui::Popup::is_any_open(ctx) {
            return;
        }
        let search_focused = ctx.memory(|memory| memory.has_focus(Id::new(TRACK_SEARCH)));
        let has_track = self.state.playback.path.is_some();
        ctx.input_mut(|input| {
            if input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::O) {
                actions.push(Action::Open(false));
            } else if input.consume_key(Modifiers::CTRL, Key::O) {
                actions.push(Action::Open(true));
            }
            for (key, action) in [(Key::L, Action::OpenLyrics), (Key::E, Action::EditLyrics)] {
                if has_track && input.consume_key(Modifiers::CTRL, key) {
                    actions.push(action);
                }
            }
            if has_track && input.consume_key(Modifiers::NONE, Key::F5) {
                actions.push(Action::ReloadLyrics);
            }
            if input.consume_key(Modifiers::CTRL, Key::M) {
                actions.push(Action::Mute);
            }
            if !search_focused {
                for (key, action) in [
                    (Key::ArrowLeft, Action::Adjacent(false)),
                    (Key::ArrowRight, Action::Adjacent(true)),
                    (Key::OpenBracket, Action::LoopA),
                    (Key::CloseBracket, Action::LoopB),
                ] {
                    if input.consume_key(Modifiers::CTRL, key) {
                        actions.push(action);
                    }
                }
                if input.consume_key(Modifiers::NONE, Key::Delete) {
                    actions.push(Action::Remove);
                }
                if self.selected.is_some() && input.consume_key(Modifiers::NONE, Key::Enter) {
                    actions.push(Action::PlaySelected);
                }
                if input.consume_key(Modifiers::NONE, Key::Space) {
                    actions.push(Action::Play);
                }
            }
        });
    }
}

impl eframe::App for Player {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let picked_lyrics = self.poll_picker();
        let imported = self.state.poll_import();
        let switched = self.state.poll_playback();
        let reloaded = self.state.reap_editors();
        if imported || switched {
            self.sync_selection();
        }
        if self.scan_fonts || picked_lyrics || reloaded {
            self.check_fonts(ctx);
        }
        if self
            .state
            .save_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.state.save();
        }
        let title = if self.state.playback.path.is_some() {
            format!("{} — {TITLE}", self.song())
        } else {
            TITLE.into()
        };
        if title != self.title {
            self.title = title;
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(self.title.clone()));
        }

        let paths = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect()
        });
        self.state.import(paths, false);
        let mut actions = Vec::new();
        self.shortcuts(ctx, &mut actions);
        let panel = egui::Frame::side_top_panel(&ctx.style());
        egui::TopBottomPanel::top("menu")
            .frame(panel.inner_margin(egui::Margin::symmetric(14, 5)))
            .show(ctx, |ui| self.menu(ui, &mut actions));
        egui::TopBottomPanel::bottom("transport")
            .exact_height(85.0)
            .frame(panel.inner_margin(egui::Margin::symmetric(14, 10)))
            .show(ctx, |ui| self.transport(ui, &mut actions));
        egui::SidePanel::right("library")
            .frame(panel.inner_margin(egui::Margin::same(12)))
            .resizable(true)
            .default_width(300.0)
            .width_range(275.0..=410.0)
            .show(ctx, |ui| self.library(ui, &mut actions));
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(16)))
            .show(ctx, |ui| self.stage(ui, &mut actions));
        self.preferences(ctx);
        if !actions.is_empty() {
            for action in actions {
                if let Err(error) = self.command(action, ctx, frame) {
                    self.state.notice = error;
                }
            }
            ctx.request_repaint();
        }
        if matches!(self.state.playback.phase, Phase::Playing | Phase::Loading) {
            ctx.request_repaint_after(Duration::from_millis(29));
        } else if self.state.needs_background_poll()
            || self.state.playback.ready()
            || self.picker.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        for deadline in [self.state.save_at, self.state.sleep_until]
            .into_iter()
            .flatten()
        {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.state.save();
    }
}

fn item(
    ui: &mut Ui,
    actions: &mut Vec<Action>,
    label: &str,
    shortcut: &str,
    enabled: bool,
    action: Action,
) {
    if ui
        .add_enabled(enabled, Button::new(label).shortcut_text(shortcut))
        .clicked()
    {
        actions.push(action);
        ui.close();
    }
}

fn toggle_item(ui: &mut Ui, actions: &mut Vec<Action>, label: &str, checked: bool, action: Action) {
    if ui.selectable_label(checked, label).clicked() {
        actions.push(action);
        ui.close();
    }
}

fn clock(milliseconds: u64) -> String {
    format!(
        "{:02}:{:02}.{:03}",
        milliseconds / 60_000,
        milliseconds / 1000 % 60,
        milliseconds % 1000
    )
}

fn track_name(path: &Path) -> String {
    path.file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn track_dialog(frame: &eframe::Frame, current: Option<&Path>) -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new().set_parent(frame);
    match current.and_then(Path::parent) {
        Some(directory) => dialog.set_directory(directory),
        None => dialog,
    }
}

pub(crate) fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "Noto Sans JP".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../../assets/fonts/NotoSansJP-Regular.otf"
        ))),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .push("Noto Sans JP".into());
    if let Some(data) = windows_font("segoeuib.ttf") {
        let name = String::from("Segoe UI Bold");
        fonts
            .font_data
            .insert(name.clone(), Arc::new(FontData::from_owned(data)));
        let mut fallback = fonts.families[&FontFamily::Proportional].clone();
        fallback.insert(0, name);
        fonts
            .families
            .insert(FontFamily::Name(BOLD_FAMILY.into()), fallback);
    }
    ctx.set_fonts(fonts);
}

fn windows_font(file: &str) -> Option<Vec<u8>> {
    let folder = PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
    std::fs::read(folder.join(file)).ok()
}

fn add_windows_font(ctx: &egui::Context, name: &str, file: &str) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    if let Some(data) = windows_font(file) {
        let mut families = vec![FontFamily::Proportional];
        let bold = FontFamily::Name(BOLD_FAMILY.into());
        if ctx.fonts(|fonts| fonts.definitions().families.contains_key(&bold)) {
            families.push(bold);
        }
        ctx.add_font(FontInsert::new(
            name,
            FontData::from_owned(data),
            families
                .into_iter()
                .map(|family| InsertFontFamily {
                    family,
                    priority: FontPriority::Lowest,
                })
                .collect(),
        ));
    }
    ctx.request_repaint();
}

pub fn run(paths: Vec<PathBuf>) -> Result<(), String> {
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1060.0, 690.0])
        .with_min_inner_size([750.0, 480.0])
        .with_drag_and_drop(true);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|creation| Ok(Box::new(Player::new(&creation.egui_ctx, paths)))),
    )
    .map_err(|error| error.to_string())
}
