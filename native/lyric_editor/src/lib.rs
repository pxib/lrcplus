#![cfg(windows)]

mod appearance;
mod dialogs;
mod document;
mod lyric_source;
mod playback;
mod player;
mod player_library;
mod player_lyrics;
mod player_renderer;
mod player_state;
mod text_edit;
mod win32;
mod window;

pub use player::run as run_player;
pub use window::run as run_editor;

pub fn report_error(title: &str, error: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};
    win32::message(std::ptr::null_mut(), title, error, MB_OK | MB_ICONERROR);
}
