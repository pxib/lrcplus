use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    Track,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum View {
    #[default]
    Queue,
    Library,
    Favorites,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub queue: Vec<PathBuf>,
    pub tracks: Vec<PathBuf>,
    pub favorites: Vec<PathBuf>,
    pub current: Option<usize>,
    pub repeat: Repeat,
    pub shuffle: bool,
    pub volume: u8,
    pub muted: bool,
    pub speed: u16,
    pub gapless: bool,
    pub crossfade_ms: u32,
    pub equalizer: Option<[i8; 3]>,
    pub translations: bool,
    pub readings: bool,
    #[serde(skip)]
    order: Vec<usize>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            queue: Vec::new(),
            tracks: Vec::new(),
            favorites: Vec::new(),
            current: None,
            repeat: Repeat::Off,
            shuffle: false,
            volume: 45,
            muted: false,
            speed: 100,
            gapless: true,
            crossfade_ms: 0,
            equalizer: None,
            translations: true,
            readings: true,
            order: Vec::new(),
        }
    }
}

impl Library {
    fn settings_path() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|folder| {
            PathBuf::from(folder)
                .join("LRCPlus")
                .join("rust-player.json")
        })
    }

    pub fn load() -> (Self, Option<String>) {
        let Some(path) = Self::settings_path() else {
            return (Self::default(), None);
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> (Self, Option<String>) {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (Self::default(), None)
            }
            Err(error) => {
                return (
                    Self::default(),
                    Some(format!("Could not read player settings. {error}")),
                )
            }
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(mut library) => {
                library.current = library.current.filter(|&row| row < library.queue.len());
                library.volume = library.volume.min(100);
                library.speed = library.speed.clamp(25, 200);
                library.crossfade_ms = library.crossfade_ms.min(10_000);
                library.equalizer = library
                    .equalizer
                    .map(|bands| bands.map(|gain| gain.clamp(-12, 12)));
                library.reset_order();
                (library, None)
            }
            Err(error) => (
                Self::default(),
                Some(format!("Could not load player settings. {error}")),
            ),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::settings_path() else {
            return Err("Windows did not provide a local settings folder.".into());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        let parent = path
            .parent()
            .ok_or("The player settings path has no file name.")?;
        fs::create_dir_all(parent)
            .and_then(|_| write_atomic(path, &bytes))
            .map_err(|error| format!("Could not save player settings. {error}"))
    }

    pub fn rows(&self, view: View) -> &[PathBuf] {
        match view {
            View::Queue => &self.queue,
            View::Library => &self.tracks,
            View::Favorites => &self.favorites,
        }
    }

    pub fn add(&mut self, paths: Vec<PathBuf>) -> usize {
        let first = self.queue.len();
        let mut known: HashSet<_> = self.tracks.iter().map(|path| path_key(path)).collect();
        for path in paths {
            if known.insert(path_key(&path)) {
                self.tracks.push(path.clone());
            }
            self.queue.push(path);
        }
        if self.shuffle {
            let mut added: Vec<_> = (first..self.queue.len()).collect();
            shuffle(&mut added);
            self.order.extend(added);
        }
        first
    }

    pub fn select(&mut self, row: usize) -> Option<PathBuf> {
        let path = self.queue.get(row)?.clone();
        self.current = Some(row);
        Some(path)
    }

    pub fn favorite(&self, path: &Path) -> bool {
        let key = path_key(path);
        self.favorites.iter().any(|entry| path_key(entry) == key)
    }

    pub fn toggle_favorite(&mut self, path: PathBuf) {
        let key = path_key(&path);
        if let Some(row) = self
            .favorites
            .iter()
            .position(|entry| path_key(entry) == key)
        {
            self.favorites.remove(row);
        } else {
            self.favorites.push(path);
        }
    }

    pub fn remove(&mut self, row: usize) {
        self.queue.remove(row);
        self.current = match self.current {
            Some(current) if current == row => None,
            Some(current) if current > row => Some(current - 1),
            current => current,
        };
        self.reset_order();
    }

    pub fn move_row(&mut self, row: usize, delta: isize) -> Option<usize> {
        let to = row
            .checked_add_signed(delta)
            .filter(|&to| to < self.queue.len())?;
        self.queue.swap(row, to);
        self.current = match self.current {
            Some(current) if current == row => Some(to),
            Some(current) if current == to => Some(row),
            current => current,
        };
        for entry in &mut self.order {
            if *entry == row {
                *entry = to;
            } else if *entry == to {
                *entry = row;
            }
        }
        Some(to)
    }

    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.current = None;
        self.order.clear();
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        self.reset_order();
    }

    fn reset_order(&mut self) {
        self.order.clear();
        if self.shuffle {
            self.order
                .extend((0..self.queue.len()).filter(|&row| Some(row) != self.current));
            shuffle(&mut self.order);
            if let Some(row) = self.current {
                self.order.insert(0, row);
            }
        }
    }

    pub fn adjacent(&self, forward: bool, automatic: bool) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        if automatic && self.repeat == Repeat::Track && self.current.is_some() {
            return self.current;
        }
        let row_at = |position| {
            if self.shuffle {
                self.order[position]
            } else {
                position
            }
        };
        let position = self.current.and_then(|row| {
            if self.shuffle {
                self.order.iter().position(|&entry| entry == row)
            } else {
                Some(row)
            }
        });
        match (position, forward) {
            (None, true) => Some(row_at(0)),
            (None, false) => Some(row_at(len - 1)),
            (Some(position), true) if position + 1 < len => Some(row_at(position + 1)),
            (Some(position), false) if position > 0 => Some(row_at(position - 1)),
            (_, true) if self.repeat == Repeat::All => Some(row_at(0)),
            (_, false) if self.repeat == Repeat::All => Some(row_at(len - 1)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracks(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn queue_preserves_repeats_and_selection_across_edits() {
        let mut library = Library::default();
        library.add(tracks(&["A.wav", "B.wav", "A.wav"]));
        assert_eq!(library.queue.len(), 3);
        assert_eq!(library.tracks.len(), 2);
        library.select(2);
        assert_eq!(library.move_row(2, -1), Some(1));
        assert_eq!(library.current, Some(1));
        library.remove(0);
        assert_eq!(library.current, Some(0));
        assert_eq!(library.adjacent(true, true), Some(1));
        library.repeat = Repeat::Track;
        assert_eq!(library.adjacent(true, true), Some(0));
        assert_eq!(library.adjacent(true, false), Some(1));
        library.remove(0);
        assert_eq!(library.current, None);
        assert_eq!(library.adjacent(true, true), Some(0));
    }

    #[test]
    fn shuffle_visits_each_queue_entry_once_and_previous_uses_the_same_order() {
        let mut library = Library::default();
        library.add(tracks(&["A.wav", "B.wav", "C.wav", "B.wav"]));
        library.select(2);
        library.toggle_shuffle();
        let mut played = HashSet::from([2]);
        while let Some(next) = library.adjacent(true, true) {
            let previous = library.current;
            assert!(played.insert(next));
            library.select(next);
            assert_eq!(library.adjacent(false, false), previous);
        }
        assert_eq!(played.len(), 4);
        library.repeat = Repeat::All;
        assert_eq!(library.adjacent(true, true), Some(2));
    }

    #[test]
    fn portable_playlists_round_trip_local_paths_and_repeated_entries() {
        let directory =
            std::env::temp_dir().join(format!("lrcplus-playlists-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let track = directory.join("#音 楽.wav");
        fs::write(&track, b"").unwrap();
        let playlist = directory.join("list.m3u8");
        export(&playlist, &[track.clone(), track.clone()]).unwrap();
        let imported = import(vec![playlist.clone()]);
        assert_eq!(imported.paths, [track.clone(), track.clone()]);
        assert_eq!(imported.skipped, 0);
        assert_eq!(
            file_uri("/C:/Music/%E9%9F%B3%20A.wav"),
            Some("C:/Music/音 A.wav".into())
        );
        fs::remove_file(track).unwrap();
        fs::remove_file(playlist).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}

fn shuffle(rows: &mut [usize]) {
    let mut value = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |time| time.as_nanos() as u64 | 1);
    for end in (1..rows.len()).rev() {
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        rows.swap(end, (value % (end as u64 + 1)) as usize);
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

pub const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "mp3", "flac", "ogg", "oga", "m4a", "mp4", "aac", "alac",
];

pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|audio| ext.eq_ignore_ascii_case(audio))
        })
}

pub fn is_playlist(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8"))
}

#[derive(Default)]
pub struct Imported {
    pub paths: Vec<PathBuf>,
    pub skipped: usize,
    pub error: Option<String>,
}

pub fn import(inputs: Vec<PathBuf>) -> Imported {
    let mut imported = Imported::default();
    for path in inputs {
        let path = match std::path::absolute(path) {
            Ok(path) => path,
            Err(_) => {
                imported.skipped += 1;
                continue;
            }
        };
        if path.is_dir() {
            let start = imported.paths.len();
            scan_folder(path, &mut imported);
            imported.paths[start..].sort_by_cached_key(|path| path_key(path));
        } else if is_playlist(&path) {
            if let Err(error) = read_playlist(&path, &mut imported) {
                imported.error = Some(format!("Could not import {}. {error}", path.display()));
            }
        } else if is_audio(&path) && path.is_file() {
            imported.paths.push(path);
        } else {
            imported.skipped += 1;
        }
    }
    imported
}

fn scan_folder(folder: PathBuf, imported: &mut Imported) {
    let mut folders = vec![folder];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(folder) else {
            imported.skipped += 1;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                imported.skipped += 1;
                continue;
            };
            let path = entry.path();
            let Ok(metadata) = path.symlink_metadata() else {
                imported.skipped += 1;
                continue;
            };
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                folders.push(path);
            } else if metadata.is_file() && is_audio(&path) {
                imported.paths.push(path);
            }
        }
    }
}

fn read_playlist(path: &Path, imported: &mut Imported) -> io::Result<()> {
    let raw = fs::read(path)?;
    let text = match std::str::from_utf8(&raw) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_)
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u")) =>
        {
            const CP1252: [char; 32] = [
                '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}',
                'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›',
                'œ', '\u{9d}', 'ž', 'Ÿ',
            ];
            std::borrow::Cow::Owned(
                raw.into_iter()
                    .map(|byte| match byte {
                        0x80..=0x9f => CP1252[(byte - 0x80) as usize],
                        _ => char::from(byte),
                    })
                    .collect(),
            )
        }
        Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
    };
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let entry = if line
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
        {
            file_uri(&line[5..])
        } else {
            (!line.contains("://")).then(|| PathBuf::from(line))
        };
        let entry = entry.and_then(|entry| std::path::absolute(path.parent()?.join(entry)).ok());
        if let Some(entry) = entry.filter(|entry| is_audio(entry) && entry.is_file()) {
            imported.paths.push(entry);
        } else {
            imported.skipped += 1;
        }
    }
    Ok(())
}

fn file_uri(uri: &str) -> Option<PathBuf> {
    let mut decoded = Vec::with_capacity(uri.len());
    let mut bytes = uri.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (16 * high + low) as u8
        } else {
            byte
        });
    }
    let text = String::from_utf8(decoded).ok()?;
    let local = if let Some(local) = text.strip_prefix("///") {
        local
    } else if let Some((host, local)) = text
        .strip_prefix("//")
        .and_then(|rest| rest.split_once('/'))
    {
        if !host.eq_ignore_ascii_case("localhost") {
            return Some(format!("//{host}/{local}").into());
        }
        local
    } else {
        text.strip_prefix('/').unwrap_or(&text)
    };
    Some(local.into())
}

pub fn export(path: &Path, queue: &[PathBuf]) -> Result<(), String> {
    let mut text = String::from("#EXTM3U\n");
    for entry in queue {
        let name = entry
            .strip_prefix(path.parent().unwrap_or(Path::new("")))
            .unwrap_or(entry);
        let name = name
            .to_str()
            .ok_or("A filename cannot be represented as UTF-8.")?;
        if name.contains(['\r', '\n']) {
            return Err("M3U playlists cannot store paths with line breaks.".into());
        }
        if name.starts_with('#') {
            text.push_str(".\\");
        }
        text.push_str(name);
        text.push('\n');
    }
    write_atomic(path, text.as_bytes())
        .map_err(|error| format!("Could not save {}. {error}", path.display()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), id));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
