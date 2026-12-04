use std::ffi::OsString;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TME_QUERY, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub(crate) fn native_error(action: &str) -> String {
    format!("{action}. {}", std::io::Error::last_os_error())
}

pub(crate) fn set_text(window: HWND, text: &str) {
    let value = wide(text);
    unsafe { SetWindowTextW(window, value.as_ptr()) };
}

pub(crate) fn get_text(window: HWND) -> String {
    unsafe {
        let count = GetWindowTextLengthW(window);
        let mut buffer = vec![0; count as usize + 1];
        let len = GetWindowTextW(window, buffer.as_mut_ptr(), buffer.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buffer[..len])
    }
}

pub(crate) fn message(
    window: HWND,
    title: &str,
    text: &str,
    flags: MESSAGEBOX_STYLE,
) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(window, wide(text).as_ptr(), wide(title).as_ptr(), flags) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileDialog {
    OpenLyrics,
    SaveLyrics,
    OpenAudio,
}

pub(crate) fn select_file(
    window: HWND,
    mode: FileDialog,
    current: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let mut selected = vec![0u16; 32_768];
    let save = mode == FileDialog::SaveLyrics;
    if let Some(name) = current.filter(|_| save).and_then(Path::file_name) {
        for (position, character) in name.encode_wide().take(selected.len() - 1).enumerate() {
            selected[position] = character;
        }
    }
    let filter = wide(match mode {
        FileDialog::OpenAudio => {
            "Audio files\0*.wav;*.mp3;*.flac;*.ogg;*.oga;*.m4a;*.mp4;*.aac;*.alac\0All files\0*.*\0"
        }
        _ => "LRCX lyrics (*.lrcx)\0*.lrcx\0",
    });
    let extension = wide("lrcx");
    let title = wide(match mode {
        FileDialog::OpenLyrics => "Open LRCX",
        FileDialog::SaveLyrics => "Save LRCX As",
        FileDialog::OpenAudio => "Open Audio",
    });
    let initial_dir = current.and_then(Path::parent).map(|path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    });
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: window,
        lpstrFilter: filter.as_ptr(),
        nFilterIndex: 1,
        lpstrFile: selected.as_mut_ptr(),
        nMaxFile: selected.len() as u32,
        lpstrInitialDir: initial_dir.as_ref().map_or(null(), |dir| dir.as_ptr()),
        lpstrTitle: title.as_ptr(),
        lpstrDefExt: if save || mode == FileDialog::OpenLyrics {
            extension.as_ptr()
        } else {
            null()
        },
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | if save {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..unsafe { zeroed() }
    };
    let confirmed = unsafe {
        if save {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    };
    if confirmed != 0 {
        let len = selected
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(selected.len());
        return Ok(Some(OsString::from_wide(&selected[..len]).into()));
    }
    let error = unsafe { CommDlgExtendedError() };
    if error == 0 {
        Ok(None)
    } else {
        Err(format!("The file dialog failed (Windows error {error})."))
    }
}

pub fn add_button_hover(control: HWND) {
    unsafe { SetWindowSubclass(control, Some(button_hover), 0, 0) };
}

unsafe extern "system" fn button_hover(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_MOUSEMOVE => {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_QUERY,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            if TrackMouseEvent(&mut tracking) == 0
                || tracking.hwndTrack != window
                || tracking.dwFlags & TME_LEAVE == 0
            {
                tracking.dwFlags = TME_LEAVE;
                tracking.hwndTrack = window;
                TrackMouseEvent(&mut tracking);
                InvalidateRect(window, null(), 0);
            }
        }
        WM_MOUSELEAVE => {
            InvalidateRect(window, null(), 0);
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(window, Some(button_hover), id);
        }
        _ => {}
    }
    DefSubclassProc(window, message, wparam, lparam)
}
