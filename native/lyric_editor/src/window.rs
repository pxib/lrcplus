use std::cell::{Cell, OnceCell, RefCell};
use std::mem::{size_of, zeroed};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use lrcplus_lyric_formats_v1::{format_mora, validate_timing, LyricLine};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, DrawFocusRect, EndPaint, GetStockObject, InvalidateRect, RedrawWindow, SetBkColor,
    SetBkMode, SetDCBrushColor, SetTextColor, UpdateWindow, DC_BRUSH, DEFAULT_GUI_FONT,
    DT_END_ELLIPSIS, DT_NOPREFIX, HDC, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_INVALIDATE, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_ENDELLIPSIS, SS_NOPREFIX, SS_RIGHT};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::appearance::{fill, inset, label, rect, rounded, scale, Fonts, Layout, Palette};
use crate::dialogs::prompt;
use crate::document::EditorDocument;
use crate::playback::{from_trackbar, to_trackbar, trackbar_range, Phase, Playback, Timeline};
use crate::win32::{get_text, message, native_error, select_file, set_text, wide, FileDialog};

const TITLE: &str = "LRCPlus Lyric Editor";
const CLASS_NAME: &str = "LRCPlusRustLyricEditor";
const OPEN: u16 = 100;
const SAVE: u16 = 101;
const SAVE_AS: u16 = 102;
const EXIT: u16 = 103;
const UNDO: u16 = 104;
const REDO: u16 = 105;
const APPLY: u16 = 106;
const REVERT: u16 = 107;
const LYRICS: u16 = 108;
const TEXT: u16 = 109;
const START: u16 = 110;
const OPEN_AUDIO: u16 = 111;
const PLAY: u16 = 112;
const SEEK: u16 = 113;
const FOLLOW: u16 = 114;
const CLOCK: u16 = 115;
const AUDIO_STATUS: u16 = 116;
const NEW: u16 = 117;
const ADD: u16 = 118;
const DUPLICATE: u16 = 119;
const DELETE: u16 = 120;
const MOVE_UP: u16 = 121;
const MOVE_DOWN: u16 = 122;
const SPLIT: u16 = 123;
const MERGE: u16 = 124;
const MERGE_NEWLINE: u16 = 125;
const MARK: u16 = 126;
const SHIFT: u16 = 127;
const OFFSET: u16 = 128;
const CHECK_TIMING: u16 = 129;
const FIND: u16 = 130;
const FIND_NEXT: u16 = 131;
const REPLACE: u16 = 132;
const BOLD: u16 = 133;
const ITALIC: u16 = 134;
const STRIKE: u16 = 135;
const UNDERLINE: u16 = 136;
const QUOTE: u16 = 137;
const EDIT_WORD: u16 = 138;
const DETAILS: u16 = 139;
const PLAYBACK_TIMER: usize = 1;
const TBM_GETPOS: u32 = WM_USER;
const WORD_COLUMNS: [&str; 4] = ["Start", "End", "Word", "Reading / mora cues"];

struct State {
    document: Option<EditorDocument>,
    save_suggestion: Option<PathBuf>,
    selected: Option<usize>,
    playback: Playback,
    timeline: Timeline,
    follow: bool,
    scrubbing: Option<u64>,
    search: String,
    search_end: Option<(usize, usize)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            document: None,
            save_suggestion: None,
            selected: None,
            playback: Playback::default(),
            timeline: Timeline::default(),
            follow: true,
            scrubbing: None,
            search: String::new(),
            search_end: None,
        }
    }
}

struct App {
    instance: HINSTANCE,
    state: RefCell<State>,
    controls: OnceCell<Controls>,
    dpi: Cell<u32>,
    fonts: Cell<Fonts>,
    palette: Cell<Palette>,
    playing_row: Cell<Option<usize>>,
}

struct Controls {
    title: HWND,
    subtitle: HWND,
    new_file: HWND,
    open: HWND,
    save: HWND,
    add: HWND,
    status: HWND,
    open_audio: HWND,
    play: HWND,
    seek: HWND,
    clock: HWND,
    follow: HWND,
    audio_status: HWND,
    playback_phase: Cell<Phase>,
    playback_range: Cell<u64>,
    displayed_time: Cell<(u64, u64)>,
    lyric_heading: HWND,
    time_column: HWND,
    lyric_column: HWND,
    count: HWND,
    empty_list: HWND,
    lyrics: HWND,
    edit_heading: HWND,
    text_label: HWND,
    text: HWND,
    start_label: HWND,
    start: HWND,
    mark: HWND,
    apply: HWND,
    revert: HWND,
    detail_label: HWND,
    edit_word: HWND,
    details: HWND,
}

pub fn show_error(window: HWND, error: &str) {
    message(window, TITLE, error, MB_OK | MB_ICONERROR);
}

fn timestamp(time: f64) -> String {
    let milliseconds = (time.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}.{:03}",
        milliseconds / 60_000,
        milliseconds / 1000 % 60,
        milliseconds % 1000
    )
}

fn parse_timestamp(input: &str) -> Result<f64, String> {
    let parts: Vec<_> = input.trim().split(':').collect();
    let number = |part: &str| {
        let digits =
            |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        let accepted = part
            .split_once('.')
            .map_or_else(|| digits(part), |(a, b)| digits(a) && digits(b));
        accepted.then(|| part.parse::<f64>().ok()).flatten()
    };
    let result = match parts.as_slice() {
        [seconds] => number(seconds),
        [minutes, seconds] if minutes.bytes().all(|byte| byte.is_ascii_digit()) => number(minutes)
            .zip(number(seconds).filter(|&seconds| seconds < 60.0))
            .map(|(minutes, seconds)| minutes * 60.0 + seconds),
        _ => None,
    };
    result
        .filter(|time| (0.0..1e12).contains(time))
        .ok_or_else(|| "Enter a non-negative time in seconds or MM:SS.mmm.".into())
}

fn lyric_preview(line: &LyricLine) -> String {
    let lyric = line.text.replace('\n', "  /  ").replace('\0', "\u{fffd}");
    let preview: String = lyric.chars().take(130).collect();
    let tail = if preview.len() < lyric.len() {
        "…"
    } else {
        ""
    };
    format!("{}     {preview}{tail}", timestamp(line.start))
}

fn editor_text(line: &LyricLine) -> String {
    line.text.replace("\r\n", "\n").replace('\0', "\u{fffd}")
}

impl Controls {
    fn create(window: HWND, instance: HINSTANCE) -> Result<Self, String> {
        let child = |class: &str, text: &str, style: u32, edge, id| {
            let handle = unsafe {
                CreateWindowExW(
                    edge,
                    wide(class).as_ptr(),
                    wide(text).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    0,
                    0,
                    window,
                    id as usize as HMENU,
                    instance,
                    null(),
                )
            };
            if handle.is_null() {
                Err(native_error(&format!("Could not create {class}")))
            } else {
                Ok(handle)
            }
        };
        let button = |text, id| child("BUTTON", text, WS_TABSTOP | BS_OWNERDRAW as u32, 0, id);
        let label = |text| child("STATIC", text, SS_NOPREFIX | SS_ENDELLIPSIS, 0, 0);
        let controls = Self {
            title: label("Lyric Editor")?,
            subtitle: label("No lyric file open")?,
            new_file: button("&New", NEW)?,
            open: button("&Open…", OPEN)?,
            save: button("&Save", SAVE)?,
            play: button("Play", PLAY)?,
            seek: child("msctls_trackbar32", "", WS_TABSTOP | TBS_NOTICKS, 0, SEEK)?,
            clock: child(
                "STATIC",
                "00:00.000",
                SS_NOPREFIX | SS_RIGHT | SS_ENDELLIPSIS,
                0,
                CLOCK,
            )?,
            open_audio: button("Open Audio…", OPEN_AUDIO)?,
            audio_status: child("STATIC", "", SS_NOPREFIX | SS_ENDELLIPSIS, 0, AUDIO_STATUS)?,
            playback_phase: Cell::new(Phase::Empty),
            playback_range: Cell::new(0),
            displayed_time: Cell::new((u64::MAX, u64::MAX)),
            lyric_heading: label("Lyrics")?,
            add: button("+ Add Line", ADD)?,
            time_column: label("Time")?,
            lyric_column: label("Lyric")?,
            count: child("STATIC", "", SS_NOPREFIX | SS_RIGHT, 0, 0)?,
            lyrics: child(
                "LISTBOX",
                "",
                WS_TABSTOP
                    | WS_VSCROLL
                    | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS)
                        as u32,
                0,
                LYRICS,
            )?,
            follow: child(
                "BUTTON",
                "Follow playback",
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                0,
                FOLLOW,
            )?,
            empty_list: label("No lyrics to display")?,
            edit_heading: label("Edit lyric")?,
            status: child("STATIC", "", SS_NOPREFIX | SS_ENDELLIPSIS | SS_RIGHT, 0, 0)?,
            text_label: label("Lyric text")?,
            text: child(
                "EDIT",
                "",
                WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
                0,
                TEXT,
            )?,
            start_label: label("Start time")?,
            start: child("EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0, START)?,
            mark: button("Use Playhead", MARK)?,
            revert: button("&Revert", REVERT)?,
            apply: button("&Apply", APPLY)?,
            detail_label: label("Karaoke and readings")?,
            edit_word: button("Edit Word…", EDIT_WORD)?,
            details: child(
                "SysListView32",
                "",
                WS_TABSTOP | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_NOSORTHEADER,
                0,
                DETAILS,
            )?,
        };
        unsafe {
            SendMessageW(
                controls.details,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
            );
            SendMessageW(controls.text, EM_SETLIMITTEXT, 0x7fff_fffd, 0);
            SendMessageW(controls.start, EM_SETLIMITTEXT, 32, 0);
            SendMessageW(controls.follow, BM_SETCHECK, BST_CHECKED as usize, 0);
            for (index, label) in WORD_COLUMNS.into_iter().enumerate() {
                let mut label = wide(label);
                let column = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_SUBITEM,
                    cx: 100,
                    pszText: label.as_mut_ptr(),
                    iSubItem: index as i32,
                    ..zeroed()
                };
                SendMessageW(
                    controls.details,
                    LVM_INSERTCOLUMNW,
                    index,
                    &column as *const _ as isize,
                );
            }
        }
        Ok(controls)
    }

    fn style_interactions(&self, app: &App) {
        unsafe {
            for button in [
                self.new_file,
                self.open,
                self.save,
                self.play,
                self.open_audio,
                self.add,
                self.mark,
                self.revert,
                self.apply,
                self.edit_word,
            ] {
                crate::win32::add_button_hover(button);
            }
            SetWindowSubclass(
                self.details,
                Some(detail_header),
                0,
                app as *const App as usize,
            );
        }
    }

    fn font(&self, fonts: Fonts, dpi: u32) {
        for (handle, font) in [
            (self.title, fonts.title),
            (self.subtitle, fonts.body),
            (self.new_file, fonts.heading),
            (self.open, fonts.heading),
            (self.save, fonts.heading),
            (self.add, fonts.heading),
            (self.status, fonts.body),
            (self.open_audio, fonts.heading),
            (self.play, fonts.heading),
            (self.clock, fonts.time),
            (self.follow, fonts.body),
            (self.audio_status, fonts.heading),
            (self.lyric_heading, fonts.heading),
            (self.time_column, fonts.body),
            (self.lyric_column, fonts.body),
            (self.count, fonts.body),
            (self.empty_list, fonts.body),
            (self.lyrics, fonts.editor),
            (self.edit_heading, fonts.heading),
            (self.text_label, fonts.body),
            (self.text, fonts.editor),
            (self.start_label, fonts.body),
            (self.start, fonts.time),
            (self.mark, fonts.body),
            (self.apply, fonts.heading),
            (self.revert, fonts.body),
            (self.detail_label, fonts.heading),
            (self.edit_word, fonts.body),
            (self.details, fonts.body),
        ] {
            let font = if font.is_null() {
                unsafe { GetStockObject(DEFAULT_GUI_FONT) }
            } else {
                font
            };
            unsafe { SendMessageW(handle, WM_SETFONT, font as usize, 1) };
        }
        unsafe {
            SendMessageW(self.lyrics, LB_SETITEMHEIGHT, 0, scale(dpi, 39) as isize);
            for (field, margin) in [(self.text, 9), (self.start, 7)] {
                let margin = scale(dpi, margin) as isize;
                SendMessageW(
                    field,
                    EM_SETMARGINS,
                    (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
                    margin | (margin << 16),
                );
            }
        }
    }

    fn layout(&self, window: HWND, dpi: u32) {
        let px = |v| scale(dpi, v);
        let layout = Layout::new(window, dpi);
        let place = |handle, area: RECT| unsafe {
            MoveWindow(
                handle,
                area.left,
                area.top,
                (area.right - area.left).max(1),
                (area.bottom - area.top).max(1),
                1,
            );
        };
        let header_right = layout.header.right - px(18);
        place(
            self.title,
            rect(px(66), px(8), header_right - px(340), px(28)),
        );
        place(
            self.subtitle,
            rect(px(67), px(38), header_right - px(347), px(19)),
        );
        place(
            self.new_file,
            rect(header_right - px(270), px(15), px(76), px(34)),
        );
        place(
            self.open,
            rect(header_right - px(186), px(15), px(97), px(34)),
        );
        place(
            self.save,
            rect(header_right - px(81), px(15), px(81), px(34)),
        );

        let transport = inset(layout.transport, px(13), 0);
        let transport_center = (transport.top + transport.bottom) / 2;
        let audio_left = transport.left + px(114);
        let audio_right = transport.right - px(137);
        place(
            self.play,
            rect(transport.left, transport_center - px(18), px(98), px(36)),
        );
        place(
            self.audio_status,
            rect(
                audio_left + px(3),
                transport.top + px(10),
                audio_right - audio_left - px(4),
                px(21),
            ),
        );
        place(
            self.seek,
            rect(
                audio_left,
                transport.top + px(32),
                audio_right - audio_left - px(201),
                px(27),
            ),
        );
        place(
            self.clock,
            rect(
                audio_right - px(193),
                transport.top + px(36),
                px(193),
                px(21),
            ),
        );
        place(
            self.open_audio,
            rect(
                transport.right - px(124),
                transport_center - px(17),
                px(124),
                px(34),
            ),
        );

        let browser = layout.browser;
        let heading = browser.top + px(9);
        place(
            self.lyric_heading,
            rect(browser.left + px(15), heading + px(5), px(105), px(22)),
        );
        place(
            self.add,
            rect(browser.right - px(104), heading, px(92), px(29)),
        );
        let columns = layout.columns;
        place(
            self.time_column,
            rect(columns.left + px(11), columns.top + px(3), px(75), px(19)),
        );
        place(
            self.lyric_column,
            rect(columns.left + px(97), columns.top + px(3), px(65), px(19)),
        );
        place(self.lyrics, layout.lyrics);
        place(
            self.empty_list,
            rect(
                layout.lyrics.left + px(11),
                layout.lyrics.top + px(15),
                layout.lyrics.right - layout.lyrics.left - px(22),
                px(22),
            ),
        );
        place(
            self.follow,
            rect(
                browser.left + px(15),
                browser.bottom - px(34),
                px(128),
                px(25),
            ),
        );
        place(
            self.count,
            rect(
                browser.left + px(147),
                browser.bottom - px(30),
                browser.right - browser.left - px(163),
                px(22),
            ),
        );

        let editor = layout.editor;
        let right = layout.text.right;
        let x = layout.text.left;
        place(
            self.edit_heading,
            rect(x, editor.top + px(14), px(102), px(22)),
        );
        place(
            self.status,
            rect(
                x + px(108),
                editor.top + px(16),
                right - x - px(108),
                px(21),
            ),
        );
        place(
            self.text_label,
            rect(x, layout.text.top - px(21), right - x, px(20)),
        );
        place(self.text, inset(layout.text, px(2), px(4)));
        let timing = layout.timing;
        place(
            self.start_label,
            rect(x, timing.top + px(8), px(67), px(22)),
        );
        place(self.start, inset(layout.start, px(3), px(6)));
        place(
            self.mark,
            rect(layout.start.right + px(8), timing.top, px(108), px(32)),
        );
        place(
            self.revert,
            rect(right - px(146), timing.top, px(67), px(32)),
        );
        place(self.apply, rect(right - px(71), timing.top, px(71), px(32)));
        place(
            self.detail_label,
            rect(x, layout.details.top - px(25), right - x - px(116), px(22)),
        );
        place(
            self.edit_word,
            rect(
                right - px(105),
                layout.details.top - px(31),
                px(105),
                px(26),
            ),
        );
        place(self.details, inset(layout.details, px(1), px(1)));
        let scroll_width = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
        let available = right - x - px(3) - scroll_width;
        let time_width = px(83);
        let lyric_width = (available - time_width * 2) * 46 / 100;
        for (index, value) in [
            time_width,
            time_width,
            lyric_width,
            available - time_width * 2 - lyric_width,
        ]
        .into_iter()
        .enumerate()
        {
            unsafe {
                SendMessageW(
                    self.details,
                    LVM_SETCOLUMNWIDTH,
                    index,
                    value.max(1) as isize,
                )
            };
        }
        unsafe { InvalidateRect(window, null(), 0) };
    }

    fn apply_palette(&self, palette: Palette) {
        unsafe {
            SendMessageW(self.details, LVM_SETBKCOLOR, 0, palette.paper as isize);
            SendMessageW(self.details, LVM_SETTEXTBKCOLOR, 0, palette.paper as isize);
            SendMessageW(self.details, LVM_SETTEXTCOLOR, 0, palette.text as isize);
        }
    }

    fn list_row(&self, index: usize, line: &LyricLine) {
        let value = wide(&lyric_preview(line));
        unsafe { SendMessageW(self.lyrics, LB_INSERTSTRING, index, value.as_ptr() as isize) };
    }

    fn populate(&self, lines: &[LyricLine]) {
        let count = lines.len();
        set_text(
            self.count,
            if count == 1 {
                "1 line".into()
            } else {
                format!("{count} lines")
            }
            .as_str(),
        );
        let top = unsafe { SendMessageW(self.lyrics, LB_GETTOPINDEX, 0, 0) }.max(0) as usize;
        unsafe {
            SendMessageW(self.lyrics, WM_SETREDRAW, 0, 0);
            SendMessageW(self.lyrics, LB_RESETCONTENT, 0, 0);
        }
        for (index, line) in lines.iter().enumerate() {
            self.list_row(index, line);
        }
        unsafe {
            if !lines.is_empty() {
                SendMessageW(self.lyrics, LB_SETTOPINDEX, top.min(lines.len() - 1), 0);
            }
            SendMessageW(self.lyrics, WM_SETREDRAW, 1, 0);
            ShowWindow(
                self.empty_list,
                if lines.is_empty() { SW_SHOWNA } else { SW_HIDE },
            );
            ShowWindow(
                self.lyrics,
                if lines.is_empty() { SW_HIDE } else { SW_SHOWNA },
            );
        }
    }

    fn show_line(&self, index: Option<usize>, line: Option<&LyricLine>) {
        unsafe { SendMessageW(self.lyrics, LB_SETCURSEL, index.unwrap_or(usize::MAX), 0) };
        set_text(
            self.text,
            &line
                .map(|line| editor_text(line).replace('\n', "\r\n"))
                .unwrap_or_default(),
        );
        set_text(
            self.start,
            &line.map(|line| timestamp(line.start)).unwrap_or_default(),
        );
        unsafe { SendMessageW(self.details, LVM_DELETEALLITEMS, 0, 0) };
        if let Some(line) = line {
            for (row, segment) in line.segments.iter().enumerate() {
                let end = segment.end.map(timestamp).unwrap_or_default();
                let words = if segment.text == "\n" {
                    if line.translation_lines.contains(&(segment.visual_line + 1)) {
                        "Translation break".into()
                    } else {
                        "Line break".into()
                    }
                } else {
                    segment.text.replace('\n', " / ")
                };
                let readings = segment
                    .authored_ruby()
                    .into_iter()
                    .map(|(_, _, reading)| {
                        if segment.mora_cues.is_empty() {
                            reading.to_owned()
                        } else {
                            format_mora(reading, segment.start, &segment.mora_cues)
                                .unwrap_or_else(|| reading.to_owned())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                for (column, value) in [timestamp(segment.start), end, words, readings]
                    .into_iter()
                    .enumerate()
                {
                    let mut text = wide(&value.replace('\0', "\u{fffd}"));
                    let item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: column as i32,
                        pszText: text.as_mut_ptr(),
                        ..unsafe { zeroed() }
                    };
                    unsafe {
                        if column == 0 {
                            SendMessageW(
                                self.details,
                                LVM_INSERTITEMW,
                                0,
                                &item as *const _ as isize,
                            );
                        } else {
                            SendMessageW(
                                self.details,
                                LVM_SETITEMTEXTW,
                                row,
                                &item as *const _ as isize,
                            );
                        }
                    }
                }
            }
        }
    }

    fn show_playback(&self, state: &State, force: bool) {
        let media = &state.playback;
        let old_phase = self.playback_phase.replace(media.phase);
        if force || old_phase != media.phase {
            set_text(
                self.play,
                if media.phase == Phase::Playing {
                    "Pause"
                } else {
                    "Play"
                },
            );
            let name = media
                .path
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy())
                .unwrap_or_default();
            let status = match media.phase {
                Phase::Empty => "No audio loaded".into(),
                Phase::Loading => format!("Opening {name}…"),
                Phase::Failed => format!("{name}  ·  {}", media.error),
                _ => name.into_owned(),
            };
            set_text(self.audio_status, &status);
            unsafe {
                EnableWindow(self.play, i32::from(media.ready()));
                EnableWindow(self.seek, i32::from(media.seekable()));
            }
        }
        let duration = media.duration;
        if self.playback_range.replace(duration) != duration || force {
            let range = trackbar_range(duration);
            unsafe {
                SendMessageW(self.seek, TBM_SETRANGEMAX, 1, range as isize);
                SendMessageW(
                    self.seek,
                    TBM_SETLINESIZE,
                    0,
                    to_trackbar(1000, duration).max(1) as isize,
                );
                SendMessageW(
                    self.seek,
                    TBM_SETPAGESIZE,
                    0,
                    to_trackbar(5000, duration).max(1) as isize,
                );
            }
        }
        let position = state.scrubbing.unwrap_or(media.position);
        if state.scrubbing.is_none() {
            let slider = to_trackbar(position, duration);
            unsafe {
                if SendMessageW(self.seek, TBM_GETPOS, 0, 0) != slider as isize {
                    SendMessageW(self.seek, TBM_SETPOS, 1, slider as isize);
                }
            }
        }
        if self.displayed_time.replace((position, duration)) != (position, duration) {
            let elapsed = timestamp(position as f64 / 1000.0);
            let clock = if duration > 0 {
                format!("{elapsed} / {}", timestamp(duration as f64 / 1000.0))
            } else {
                elapsed
            };
            set_text(self.clock, &clock);
        }
    }

    fn follow_row(&self, row: usize) {
        unsafe {
            let top = SendMessageW(self.lyrics, LB_GETTOPINDEX, 0, 0).max(0) as usize;
            let height = SendMessageW(self.lyrics, LB_GETITEMHEIGHT, 0, 0).max(1) as usize;
            let mut bounds: RECT = zeroed();
            GetClientRect(self.lyrics, &mut bounds);
            let visible = (bounds.bottom.max(0) as usize / height).max(1);
            let inset = visible / 4;
            if row < top + inset || row >= top + visible - inset {
                SendMessageW(
                    self.lyrics,
                    LB_SETTOPINDEX,
                    row.saturating_sub(visible / 2),
                    0,
                );
            }
        }
    }
}

impl App {
    fn new() -> Result<Box<Self>, String> {
        let instance = unsafe { GetModuleHandleW(null()) };
        let common = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES,
        };
        if instance.is_null() || unsafe { InitCommonControlsEx(&common) } == 0 {
            return Err(native_error("Could not initialize the editor"));
        }
        Ok(Box::new(Self {
            instance,
            state: RefCell::default(),
            controls: OnceCell::new(),
            dpi: Cell::new(96),
            fonts: Cell::new(Fonts::system()),
            palette: Cell::new(Palette::current()),
            playing_row: Cell::new(None),
        }))
    }

    fn create_window(&self) -> Result<HWND, String> {
        let class_name = wide(CLASS_NAME);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: self.instance,
            hIcon: unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
            hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
            lpszClassName: class_name.as_ptr(),
            ..unsafe { zeroed() }
        };
        // Registration is reusable by the window integration tests.
        unsafe {
            RegisterClassW(&class);
        }
        let window = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide(TITLE).as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1160,
                760,
                null_mut(),
                null_mut(),
                self.instance,
                self as *const Self as _,
            )
        };
        if window.is_null() {
            Err(native_error("Could not open the editor window"))
        } else {
            Ok(window)
        }
    }

    fn configure_font(&self, dpi: u32) {
        self.dpi.set(dpi);
        let fonts = Fonts::new(dpi);
        let previous = self.fonts.replace(fonts);
        if let Some(controls) = self.controls.get() {
            controls.font(fonts, dpi);
        }
        previous.destroy();
    }

    fn draft(&self, state: &State) -> Option<(String, String)> {
        let controls = self.controls.get()?;
        let line = state.document.as_ref()?.lines().get(state.selected?)?;
        let text = get_text(controls.text).replace("\r\n", "\n");
        let time = get_text(controls.start);
        (text != editor_text(line) || time != timestamp(line.start)).then_some((text, time))
    }

    fn update_actions(&self, window: HWND, state: &State) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        let doc = state.document.as_ref();
        let pending = self.draft(state).is_some();
        let changed = pending || doc.is_some_and(EditorDocument::dirty);
        let has_line = state.selected.is_some();
        let has_words = doc
            .zip(state.selected)
            .and_then(|(doc, row)| doc.lines().get(row))
            .is_some_and(|line| {
                line.segments
                    .iter()
                    .any(|word| !word.text.trim().is_empty())
            });
        let len = doc.map_or(0, |doc| doc.lines().len());
        let has_next = state.selected.is_some_and(|row| row + 1 < len);
        let menu = unsafe { GetMenu(window) };
        let available = |id, enabled| unsafe {
            EnableMenuItem(
                menu,
                id as u32,
                MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED },
            );
        };
        let can_save =
            changed || doc.is_some_and(|doc| doc.path().is_none() && !doc.lines().is_empty());
        available(SAVE, can_save);
        available(SAVE_AS, doc.is_some());
        available(UNDO, pending || doc.is_some_and(EditorDocument::can_undo));
        available(REDO, !pending && doc.is_some_and(EditorDocument::can_redo));
        available(ADD, doc.is_some());
        for id in [
            DUPLICATE, DELETE, SPLIT, BOLD, ITALIC, STRIKE, UNDERLINE, QUOTE,
        ] {
            available(id, has_line);
        }
        for id in [MOVE_DOWN, MERGE, MERGE_NEWLINE] {
            available(id, has_next);
        }
        available(MOVE_UP, state.selected.is_some_and(|row| row > 0));
        let can_mark = has_line && state.playback.ready();
        available(MARK, can_mark);
        available(EDIT_WORD, has_words);
        for id in [SHIFT, CHECK_TIMING, FIND, FIND_NEXT, REPLACE] {
            available(id, len != 0);
        }
        available(OFFSET, doc.is_some());
        for (handle, enabled) in [
            (controls.text, has_line),
            (controls.start, has_line),
            (controls.save, can_save),
            (controls.apply, pending),
            (controls.revert, pending),
            (controls.add, doc.is_some()),
            (controls.mark, can_mark),
            (controls.edit_word, has_words),
        ] {
            unsafe { EnableWindow(handle, i32::from(enabled)) };
        }
        let filename = doc.map(|doc| {
            doc.path()
                .or(state.save_suggestion.as_deref())
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| "Untitled.lrcx".into())
        });
        let subtitle = filename
            .as_ref()
            .map(|name| {
                if changed {
                    format!("{name}  ·  Unsaved changes")
                } else {
                    name.to_string()
                }
            })
            .unwrap_or_else(|| "No lyric file open".into());
        if get_text(controls.subtitle) != subtitle {
            set_text(controls.subtitle, &subtitle);
        }
        let title = filename
            .map(|name| format!("{}{} — {TITLE}", if changed { "*" } else { "" }, name))
            .unwrap_or_else(|| TITLE.into());
        set_text(window, &title);
    }

    fn refresh(&self, window: HWND, state: &mut State, rebuild: bool) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        let lines = state
            .document
            .as_ref()
            .map_or(&[][..], EditorDocument::lines);
        if rebuild {
            state.search_end = None;
            state.timeline = Timeline::new(lines);
            controls.populate(lines);
        }
        let line = state.selected.and_then(|index| lines.get(index));
        controls.show_line(state.selected, line);
        let status = match (state.selected, line) {
            (Some(index), Some(line)) => {
                let mut label = format!("Line {}", index + 1);
                if let Some(end) = line.end {
                    label.push_str(&format!("  ·  Ends {}", timestamp(end)));
                }
                if line
                    .segments
                    .iter()
                    .any(|segment| segment.needs_timing_review)
                {
                    label.push_str("  ·  Review word timing");
                }
                label
            }
            _ if state.document.is_some() => "Add a line to start editing".into(),
            _ => "Open an LRCX file or create a new one".into(),
        };
        set_text(controls.status, &status);
        self.update_actions(window, state);
        self.update_playback(state, false);
    }

    fn open(&self, window: HWND, state: &mut State, path: &Path) -> Result<(), String> {
        let document = EditorDocument::open(path)?;
        self.set_document(window, state, document, None);
        Ok(())
    }

    fn set_document(
        &self,
        window: HWND,
        state: &mut State,
        document: EditorDocument,
        audio: Option<PathBuf>,
    ) {
        state.save_suggestion = audio.as_ref().map(|path| path.with_extension("lrcx"));
        let audio = audio.or_else(|| document.attached_audio());
        state.selected = (!document.lines().is_empty()).then_some(0);
        state.document = Some(document);
        state.playback = Playback::default();
        state.scrubbing = None;
        self.playing_row.set(None);
        if let Some(audio) = audio {
            state.playback.load(audio);
        }
        self.refresh(window, state, true);
        self.update_playback(state, true);
        if let Some(controls) = self.controls.get() {
            unsafe {
                SetFocus(if state.selected.is_some() {
                    controls.lyrics
                } else {
                    controls.add
                });
            }
        }
    }

    fn apply(&self, window: HWND, state: &mut State) -> Result<bool, String> {
        let Some((text, raw_time)) = self.draft(state) else {
            return Ok(true);
        };
        let index = state.selected.unwrap();
        let document = state.document.as_mut().unwrap();
        let current = &document.lines()[index];
        let time = if raw_time.trim() == timestamp(current.start) {
            current.start
        } else {
            parse_timestamp(&raw_time)?
        };
        let text = if text == editor_text(current) {
            current.text.clone()
        } else {
            text
        };
        document.apply(index, text, time, || {
            message(window, "Apply Lyric Edit",
                "This edit removes readings, mora cues, or translation markers attached to the changed text. Apply the edit?",
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
        })
    }

    fn save(&self, window: HWND, state: &mut State, choose_path: bool) -> Result<bool, String> {
        let Some(document) = &state.document else {
            return Ok(false);
        };
        let path = if let Some(path) = document.path().filter(|_| !choose_path) {
            path.to_owned()
        } else {
            let suggestion = document.path().or(state.save_suggestion.as_deref());
            let Some(path) = select_file(window, FileDialog::SaveLyrics, suggestion)? else {
                return Ok(false);
            };
            path
        };
        self.save_to(window, state, &path)
    }

    fn save_to(&self, window: HWND, state: &mut State, path: &Path) -> Result<bool, String> {
        if !self.apply(window, state)? {
            return Ok(false);
        }
        state.document.as_mut().unwrap().save(path)?;
        self.refresh(window, state, true);
        Ok(true)
    }

    fn can_leave(&self, window: HWND, state: &mut State) -> Result<bool, String> {
        if self.draft(state).is_none()
            && !state.document.as_ref().is_some_and(EditorDocument::dirty)
        {
            return Ok(true);
        }
        match message(
            window,
            TITLE,
            "Save your changes before closing this lyric file?",
            MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON1,
        ) {
            IDYES => self.save(window, state, false),
            IDNO => Ok(true),
            _ => Ok(false),
        }
    }

    fn update_playback(&self, state: &State, force: bool) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        controls.show_playback(state, force);
        let active = state
            .document
            .as_ref()
            .filter(|_| state.playback.ready())
            .and_then(|document| {
                state
                    .timeline
                    .at(state.playback.position, document.offset_ms())
            });
        let previous = self.playing_row.replace(active);
        if previous != active {
            if let Some(row) = active.filter(|_| state.follow) {
                controls.follow_row(row);
            }
            unsafe {
                InvalidateRect(controls.lyrics, null(), 0);
            }
        }
    }

    fn seekbar_changed(&self, event: u32) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let Some(controls) = self.controls.get() else {
            return;
        };
        if !state.playback.seekable() {
            return;
        }
        let value = unsafe { SendMessageW(controls.seek, TBM_GETPOS, 0, 0) }.max(0) as u64;
        let position = from_trackbar(value, state.playback.duration);
        match event {
            TB_THUMBTRACK => state.scrubbing = Some(position),
            TB_ENDTRACK if state.scrubbing.is_none() => return,
            _ => {
                state.scrubbing = None;
                if state.playback.position != position {
                    state.playback.seek(position);
                }
            }
        }
        self.update_playback(&state, false);
    }

    fn paint(&self, window: HWND) {
        let mut paint: PAINTSTRUCT = unsafe { zeroed() };
        let dc = unsafe { BeginPaint(window, &mut paint) };
        let p = self.palette.get();
        if !dc.is_null() {
            fill(dc, paint.rcPaint, p.canvas);
            let dpi = self.dpi.get();
            let px = |v| scale(dpi, v);
            let layout = Layout::new(window, dpi);
            fill(dc, layout.header, p.paper);
            fill(
                dc,
                RECT {
                    top: layout.header.bottom - 1,
                    ..layout.header
                },
                p.line,
            );
            let mark = rect(px(20), px(14), px(36), px(36));
            rounded(dc, mark, px(11), p.accent, p.accent);
            for (y, width) in [(11, 17), (17, 13), (23, 17)] {
                rounded(
                    dc,
                    rect(mark.left + px(9), mark.top + px(y), px(width), px(2)),
                    px(2),
                    p.accent_text,
                    p.accent_text,
                );
            }

            rounded(dc, layout.transport, px(15), p.transport, p.line);
            for panel in [layout.browser, layout.editor] {
                rounded(dc, panel, px(15), p.paper, p.line);
            }
            rounded(dc, layout.columns, px(7), p.field, p.field);
            fill(
                dc,
                RECT {
                    top: layout.columns.bottom - 1,
                    ..layout.columns
                },
                p.line,
            );
            fill(
                dc,
                rect(
                    layout.lyrics.left,
                    layout.lyrics.bottom + px(5),
                    layout.lyrics.right - layout.lyrics.left,
                    1,
                ),
                p.line,
            );

            if let Some(controls) = self.controls.get() {
                let focused = unsafe { GetFocus() };
                for (control, bounds) in
                    [(controls.text, layout.text), (controls.start, layout.start)]
                {
                    let border = if focused == control { p.accent } else { p.line };
                    rounded(dc, bounds, px(8), p.field, border);
                }
            }
            rounded(dc, layout.details, px(7), p.paper, p.line);
        }
        unsafe { EndPaint(window, &paint) };
    }

    fn control_colors(&self, dc: HDC, control: HWND) -> LRESULT {
        let p = self.palette.get();
        let Some(c) = self.controls.get() else {
            return 0;
        };
        let (background, ink) = if [c.clock, c.audio_status, c.seek].contains(&control) {
            (p.transport, p.text)
        } else if [c.time_column, c.lyric_column].contains(&control) {
            (p.field, p.muted)
        } else if [c.text, c.start].contains(&control) {
            (p.field, p.text)
        } else if [
            c.subtitle,
            c.status,
            c.count,
            c.empty_list,
            c.text_label,
            c.start_label,
        ]
        .contains(&control)
        {
            (p.paper, p.muted)
        } else {
            (p.paper, p.text)
        };
        unsafe {
            SetTextColor(dc, ink);
            SetBkColor(dc, background);
            SetBkMode(dc, TRANSPARENT as i32);
            SetDCBrushColor(dc, background);
            GetStockObject(DC_BRUSH) as LRESULT
        }
    }

    fn draw_button(&self, draw: &DRAWITEMSTRUCT) {
        let p = self.palette.get();
        let id = draw.CtlID as u16;
        let outer = if matches!(id, PLAY | OPEN_AUDIO) {
            p.transport
        } else {
            p.paper
        };
        crate::appearance::draw_button(
            draw,
            p,
            self.dpi.get(),
            outer,
            matches!(id, PLAY | SAVE | APPLY),
            id == PLAY,
        );
    }

    fn draw_lyric(&self, draw: &DRAWITEMSTRUCT) {
        let p = self.palette.get();
        let px = |v| scale(self.dpi.get(), v);
        fill(draw.hDC, draw.rcItem, p.paper);
        if draw.itemID == u32::MAX {
            return;
        }
        let active = self.playing_row.get() == Some(draw.itemID as usize);
        let selected = draw.itemState & ODS_SELECTED != 0;
        let (background, ink, time_ink) = if selected {
            (p.selected, p.selected_text, p.selected_text)
        } else if active {
            (p.live, p.live_text, p.live_text)
        } else if !p.high_contrast && draw.itemID % 2 == 1 {
            (p.field, p.text, p.muted)
        } else {
            (p.paper, p.text, p.muted)
        };
        let row = inset(draw.rcItem, px(1), px(2));
        let focused = draw.itemState & ODS_FOCUS != 0;
        if background != p.paper || focused {
            let border = if focused && !p.high_contrast {
                p.accent
            } else {
                background
            };
            rounded(draw.hDC, row, px(8), background, border);
        }

        let count = unsafe { SendMessageW(draw.hwndItem, LB_GETTEXTLEN, draw.itemID as usize, 0) };
        if count < 0 {
            return;
        }
        let mut text = vec![0u16; count as usize + 1];
        if unsafe {
            SendMessageW(
                draw.hwndItem,
                LB_GETTEXT,
                draw.itemID as usize,
                text.as_mut_ptr() as isize,
            )
        } < 0
        {
            return;
        }
        let content = &text[..count as usize];
        let boundary = content
            .iter()
            .position(|&ch| ch == b' ' as u16)
            .unwrap_or(content.len());
        let start = (boundary + 5).min(content.len());
        let fonts = self.fonts.get();
        let time = rect(
            draw.rcItem.left + px(11),
            row.top,
            px(82),
            row.bottom - row.top,
        );
        let words = RECT {
            left: draw.rcItem.left + px(97),
            right: row.right - px(21),
            ..row
        };
        label(
            draw.hDC,
            time,
            fonts.time,
            time_ink,
            &content[..boundary],
            DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        label(
            draw.hDC,
            words,
            fonts.editor,
            ink,
            &content[start..],
            DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        if active {
            let y = (row.top + row.bottom) / 2 - px(4);
            let dot = rect(row.right - px(14), y, px(8), px(8));
            let ink = if selected {
                p.selected_text
            } else {
                p.live_text
            };
            rounded(draw.hDC, dot, px(8), ink, ink);
        }
        if focused && p.high_contrast {
            unsafe { DrawFocusRect(draw.hDC, &inset(row, px(2), px(1))) };
        }
    }

    fn edit_document(&self, window: HWND, state: &mut State, command: u16) -> Result<(), String> {
        if state.document.is_none() {
            return Ok(());
        }
        let controls = self.controls.get().unwrap();
        let split_at = if command == SPLIT {
            caret_position(controls.text)
        } else {
            0
        };
        let pending = self.draft(state).is_some();
        let word = if command == EDIT_WORD {
            let selected = unsafe {
                SendMessageW(
                    controls.details,
                    LVM_GETNEXTITEM,
                    usize::MAX,
                    LVNI_SELECTED as isize,
                )
            };
            let line = state
                .selected
                .and_then(|row| state.document.as_ref()?.lines().get(row));
            let chunk = line.and_then(|line| line.segments.get(selected as usize));
            let chunk = chunk
                .filter(|segment| !segment.text.trim().is_empty())
                .ok_or("Select a word in the karaoke and readings table.")?;
            Some((selected as usize, chunk.text.clone()))
        } else {
            None
        };
        if !self.apply(window, state)? {
            return Ok(());
        }
        if pending {
            self.refresh(window, state, true);
        }
        if matches!(command, FIND | FIND_NEXT) {
            return self.find(window, state, command == FIND);
        }
        let current = state.selected;
        let document = state.document.as_mut().unwrap();
        let selection = match (command, current) {
            (ADD, _) => Some(document.add_line(current)),
            (DUPLICATE, Some(row)) => Some(document.duplicate_line(row)),
            (DELETE, Some(row)) => document.delete_line(row),
            (MOVE_UP | MOVE_DOWN, Some(row)) => {
                Some(document.move_line(row, if command == MOVE_UP { -1 } else { 1 }))
            }
            (SPLIT, Some(row)) => Some(document.split_line(row, split_at, || {
                message(
                    window,
                    "Split Lyric",
                    "Splitting inside this timed reading removes its mora cues. Split the lyric?",
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                ) == IDYES
            })?),
            (MERGE | MERGE_NEWLINE, Some(row)) => {
                document.merge_next(row, command == MERGE_NEWLINE)?;
                current
            }
            (BOLD..=QUOTE, Some(row)) => {
                document.toggle_format(
                    row,
                    if command == QUOTE {
                        0
                    } else {
                        1 << (command - BOLD)
                    },
                );
                current
            }
            (MARK, Some(row)) if state.playback.ready() => {
                let time =
                    ((state.playback.position as f64 - document.offset_ms()) / 1000.0).max(0.0);
                document.apply(row, document.lines()[row].text.clone(), time, || true)?;
                current
            }
            (EDIT_WORD, Some(row)) => {
                let (word, base) = word.as_ref().unwrap();
                let segment = document.lines()[row].segments.get(*word)
                    .filter(|segment| segment.text == *base)
                    .ok_or("The lyric changed. Select the word again in the karaoke and readings table.")?;
                let old_start = timestamp(segment.start);
                let readings = segment.authored_ruby();
                let mut fields = vec![("Word start (seconds or MM:SS.mmm)", old_start.as_str())];
                let reading = match readings.as_slice() {
                    [] => Some(String::new()),
                    [(0, end, reading)] if *end == segment.text.chars().count() => {
                        format_mora(reading, segment.start, &segment.mora_cues)
                    }
                    _ => None,
                };
                if let Some(reading) = &reading {
                    fields.push((
                        "Furigana (optional mora timestamps in angle brackets)",
                        reading,
                    ));
                }
                if let Some(values) = prompt(self.instance, window, "Edit Word", &fields, "Apply")?
                {
                    let start = if values[0] == old_start {
                        segment.start
                    } else {
                        parse_timestamp(&values[0])?
                    };
                    let new_reading = values
                        .get(1)
                        .filter(|value| Some(*value) != reading.as_ref());
                    document.edit_word(row, *word, start, new_reading.map(String::as_str))?;
                }
                current
            }
            (SHIFT, _) => {
                if let Some(values) = prompt(
                    self.instance,
                    window,
                    "Shift All Timings",
                    &[("Shift in milliseconds (positive or negative)", "0")],
                    "Shift",
                )? {
                    document.shift_all(parse_milliseconds(&values[0])?, current)?;
                }
                current
            }
            (OFFSET, _) => {
                let offset = format!("{:.0}", document.offset_ms());
                if let Some(values) = prompt(
                    self.instance,
                    window,
                    "Playback Offset",
                    &[("Offset in milliseconds (positive delays lyrics)", &offset)],
                    "Apply",
                )? {
                    document.set_offset(parse_milliseconds(&values[0])?, current);
                }
                current
            }
            (CHECK_TIMING, _) => {
                let duration =
                    (state.playback.duration > 0).then_some(state.playback.duration as f64);
                let issues = validate_timing(document.lines(), duration, document.offset_ms());
                let text = if issues.is_empty() {
                    "No timing issues found.".into()
                } else {
                    let mut text = issues
                        .iter()
                        .take(16)
                        .map(|(line, note)| format!("Line {}  {note}", line + 1))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if issues.len() > 16 {
                        text.push_str(&format!("\n\n{} more timing issues.", issues.len() - 16));
                    }
                    text
                };
                message(window, "Check Timing", &text, MB_OK | MB_ICONINFORMATION);
                current
            }
            (REPLACE, _) => {
                if let Some(values) = prompt(
                    self.instance,
                    window,
                    "Replace Lyric Text",
                    &[
                        ("Find (case-sensitive)", &state.search),
                        ("Replace with", ""),
                    ],
                    "Replace All",
                )? {
                    if values[0].is_empty() {
                        return Err("Enter text to find.".into());
                    }
                    state.search.clone_from(&values[0]);
                    let count = document.replace_all(&values[0], &values[1], current, || {
                        message(window, "Replace Lyric Text",
                            "Replacing this text removes annotations attached to some matches. Replace all matches?",
                            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
                    });
                    if count > 0 {
                        message(
                            window,
                            "Replace Lyric Text",
                            &format!("{count} matches replaced."),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                }
                current
            }
            _ => current,
        };
        state.selected = selection;
        self.refresh(window, state, true);
        if let Some((word, _)) = word {
            let item = LVITEMW {
                state: LVIS_SELECTED | LVIS_FOCUSED,
                stateMask: LVIS_SELECTED | LVIS_FOCUSED,
                ..unsafe { zeroed() }
            };
            unsafe {
                SendMessageW(
                    controls.details,
                    LVM_SETITEMSTATE,
                    word,
                    &item as *const _ as isize,
                );
                SendMessageW(controls.details, LVM_ENSUREVISIBLE, word, 0);
            }
        }
        if matches!(command, ADD | DUPLICATE | SPLIT) && selection.is_some() {
            unsafe {
                SetFocus(controls.text);
            }
        }
        Ok(())
    }

    fn find(&self, window: HWND, state: &mut State, ask: bool) -> Result<(), String> {
        if ask || state.search.is_empty() {
            let Some(values) = prompt(
                self.instance,
                window,
                "Find Lyric Text",
                &[("Find (case-sensitive)", &state.search)],
                "Find Next",
            )?
            else {
                return Ok(());
            };
            if values[0].is_empty() {
                return Err("Enter text to find.".into());
            }
            state.search.clone_from(&values[0]);
            state.search_end = None;
        }
        let lines = state.document.as_ref().unwrap().lines();
        if lines.is_empty() {
            return Ok(());
        }
        let start = state.selected.unwrap_or(0);
        let from = state
            .search_end
            .filter(|&(line, _)| line == start)
            .map_or(0, |(_, end)| end);
        let found = (0..=lines.len()).find_map(|distance| {
            let index = (start + distance) % lines.len();
            let text = lines[index].text.as_str();
            let begin = if distance == 0 {
                text.get(from..)?.find(&state.search).map(|hit| from + hit)
            } else if distance == lines.len() {
                text.get(..from)?.find(&state.search)
            } else {
                text.find(&state.search)
            }?;
            Some((index, begin))
        });
        let Some((row, begin)) = found else {
            message(
                window,
                "Find Lyric Text",
                "No matching lyric text found.",
                MB_OK | MB_ICONINFORMATION,
            );
            return Ok(());
        };
        let end = begin + state.search.len();
        let (start_unit, end_unit) = (
            edit_units(&lines[row].text[..begin]),
            edit_units(&lines[row].text[..end]),
        );
        state.search_end = Some((row, end));
        state.selected = Some(row);
        self.refresh(window, state, false);
        let editor = self.controls.get().unwrap().text;
        unsafe {
            SetFocus(editor);
            SendMessageW(editor, EM_SETSEL, start_unit, end_unit as isize);
            SendMessageW(editor, EM_SCROLLCARET, 0, 0);
        }
        Ok(())
    }

    fn command(&self, window: HWND, id: u16, notification: u16) -> Result<(), String> {
        if matches!(id, TEXT | START) && notification == EN_CHANGE as u16 {
            if let Ok(state) = self.state.try_borrow() {
                self.update_actions(window, &state);
            }
            return Ok(());
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        match (id, notification) {
            (OPEN, _) => {
                if let Some(path) = select_file(window, FileDialog::OpenLyrics, None)? {
                    if self.can_leave(window, &mut state)? {
                        self.open(window, &mut state, &path)?;
                    }
                }
            }
            (NEW, _) => {
                if self.can_leave(window, &mut state)? {
                    self.set_document(window, &mut state, EditorDocument::new(), None);
                }
            }
            (OPEN_AUDIO, _) => {
                let initial = state
                    .playback
                    .path
                    .as_deref()
                    .or_else(|| state.document.as_ref().and_then(EditorDocument::path));
                if let Some(path) = select_file(window, FileDialog::OpenAudio, initial)? {
                    state.scrubbing = None;
                    state.playback.load(path);
                    self.update_playback(&state, true);
                }
            }
            (PLAY, _) => {
                state.playback.toggle();
                self.update_playback(&state, false);
            }
            (FOLLOW, _) => {
                let controls = self.controls.get().unwrap();
                state.follow = unsafe { SendMessageW(controls.follow, BM_GETCHECK, 0, 0) }
                    == BST_CHECKED as isize;
                if let Some(row) = self.playing_row.get().filter(|_| state.follow) {
                    controls.follow_row(row);
                }
            }
            (SAVE | SAVE_AS, _) => {
                self.save(window, &mut state, id == SAVE_AS)?;
            }
            (EXIT, _) => {
                if self.can_leave(window, &mut state)? {
                    unsafe {
                        DestroyWindow(window);
                    }
                }
            }
            (APPLY, _) => {
                if self.apply(window, &mut state)? {
                    self.refresh(window, &mut state, true);
                }
            }
            (REVERT, _) => self.refresh(window, &mut state, false),
            (ADD..=EDIT_WORD, _) => self.edit_document(window, &mut state, id)?,
            (UNDO | REDO, _) => {
                if id == UNDO && self.draft(&state).is_some() {
                    let focus = unsafe { GetFocus() };
                    let controls = self.controls.get().unwrap();
                    if [controls.text, controls.start].contains(&focus)
                        && unsafe { SendMessageW(focus, EM_CANUNDO, 0, 0) } != 0
                    {
                        unsafe {
                            SendMessageW(focus, EM_UNDO, 0, 0);
                        }
                        self.update_actions(window, &state);
                    } else {
                        self.refresh(window, &mut state, false);
                    }
                } else if let Some(document) = &mut state.document {
                    let selected = if id == UNDO {
                        document.undo()
                    } else {
                        document.redo()
                    };
                    if let Some(selected) = selected {
                        state.selected = selected;
                        self.refresh(window, &mut state, true);
                    }
                }
            }
            (LYRICS, notification)
                if notification == LBN_SELCHANGE as u16 || notification == LBN_DBLCLK as u16 =>
            {
                let controls = self.controls.get().unwrap();
                let selection = unsafe { SendMessageW(controls.lyrics, LB_GETCURSEL, 0, 0) };
                if selection >= 0 && Some(selection as usize) != state.selected {
                    let pending = self.draft(&state).is_some();
                    match self.apply(window, &mut state) {
                        Ok(true) => {
                            state.selected = Some(selection as usize);
                            self.refresh(window, &mut state, pending);
                        }
                        declined => {
                            unsafe {
                                SendMessageW(
                                    controls.lyrics,
                                    LB_SETCURSEL,
                                    state.selected.unwrap_or(usize::MAX),
                                    0,
                                );
                            }
                            declined?;
                            return Ok(());
                        }
                    }
                }
                if selection >= 0 && notification == LBN_DBLCLK as u16 {
                    if let Some(document) = state.document.as_ref() {
                        if let Some(line) = document.lines().get(selection as usize) {
                            let ms = (line.start * 1000.0 + document.offset_ms())
                                .round()
                                .max(0.0) as u64;
                            state.playback.seek(ms);
                            self.update_playback(&state, false);
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn parse_milliseconds(value: &str) -> Result<f64, String> {
    value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|&value| value.unsigned_abs() < 1_000_000_000_000)
        .map(|value| value as f64)
        .ok_or_else(|| "Enter a whole number of milliseconds.".into())
}

fn caret_position(editor: HWND) -> usize {
    let mut start = 0_u32;
    unsafe {
        SendMessageW(editor, EM_GETSEL, &mut start as *mut u32 as usize, 0);
    }
    let text = get_text(editor);
    let mut units = 0;
    let mut bytes = 0;
    for ch in text.chars() {
        units += ch.len_utf16();
        if units > start as usize {
            break;
        }
        bytes += ch.len_utf8();
    }
    text[..bytes].replace("\r\n", "\n").chars().count()
}

fn edit_units(text: &str) -> usize {
    text.replace("\r\n", "\n").encode_utf16().count()
        + text.bytes().filter(|&ch| ch == b'\n').count()
}

unsafe extern "system" fn detail_header(
    table: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    app: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(table, Some(detail_header), id);
    } else if message == WM_NOTIFY {
        let app = &*(app as *const App);
        let p = app.palette.get();
        let header = &*(lparam as *const NMHDR);
        if !p.high_contrast
            && header.code == NM_CUSTOMDRAW
            && header.hwndFrom == SendMessageW(table, LVM_GETHEADER, 0, 0) as HWND
        {
            let item = &*(lparam as *const NMCUSTOMDRAW);
            if item.dwDrawStage == CDDS_PREPAINT {
                let mut area = zeroed();
                GetClientRect(header.hwndFrom, &mut area);
                fill(item.hdc, area, p.field);
                fill(
                    item.hdc,
                    RECT {
                        top: area.bottom - 1,
                        ..area
                    },
                    p.line,
                );
                return CDRF_NOTIFYITEMDRAW as LRESULT;
            }
            if item.dwDrawStage == CDDS_ITEMPREPAINT {
                if let Some(column) = WORD_COLUMNS.get(item.dwItemSpec) {
                    let mut area = zeroed();
                    SendMessageW(
                        header.hwndFrom,
                        HDM_GETITEMRECT,
                        item.dwItemSpec,
                        &mut area as *mut RECT as isize,
                    );
                    let text = wide(column);
                    label(
                        item.hdc,
                        inset(area, scale(app.dpi.get(), 5), 0),
                        app.fonts.get().body,
                        p.muted,
                        &text[..text.len() - 1],
                        DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                    fill(
                        item.hdc,
                        RECT {
                            left: area.right - 1,
                            ..area
                        },
                        p.line,
                    );
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
            }
        }
    }
    DefSubclassProc(table, message, wparam, lparam)
}

impl Drop for App {
    fn drop(&mut self) {
        self.fonts.get().destroy();
    }
}

fn install_menu(window: HWND) {
    unsafe {
        let menu = CreateMenu();
        let groups: &[(&str, &[(&str, u16)])] = &[
            (
                "&File",
                &[
                    ("&New LRCX\tCtrl+N", NEW),
                    ("&Open…\tCtrl+O", OPEN),
                    ("Open Audio…\tCtrl+Shift+O", OPEN_AUDIO),
                    ("&Save\tCtrl+S", SAVE),
                    ("Save &As…\tCtrl+Shift+S", SAVE_AS),
                    ("", 0),
                    ("E&xit", EXIT),
                ],
            ),
            (
                "&Edit",
                &[
                    ("&Undo\tCtrl+Z", UNDO),
                    ("&Redo\tCtrl+Y", REDO),
                    ("", 0),
                    ("&Find…\tCtrl+F", FIND),
                    ("Find &Next\tF3", FIND_NEXT),
                    ("&Replace…\tCtrl+H", REPLACE),
                ],
            ),
            (
                "&Lines",
                &[
                    ("&Add Line\tCtrl+Insert", ADD),
                    ("&Duplicate Line", DUPLICATE),
                    ("D&elete Line", DELETE),
                    ("", 0),
                    ("Move &Up", MOVE_UP),
                    ("Move &Down", MOVE_DOWN),
                    ("", 0),
                    ("&Split at Cursor", SPLIT),
                    ("&Merge With Next", MERGE),
                    ("Merge With Next on New &Line", MERGE_NEWLINE),
                ],
            ),
            (
                "F&ormat",
                &[
                    ("&Bold\tCtrl+B", BOLD),
                    ("&Italic\tCtrl+I", ITALIC),
                    ("&Underline\tCtrl+U", UNDERLINE),
                    ("&Strikethrough", STRIKE),
                    ("&Block Quote", QUOTE),
                ],
            ),
            (
                "&Timing",
                &[
                    ("&Mark at Playhead", MARK),
                    ("&Edit Word…", EDIT_WORD),
                    ("&Shift All Timings…", SHIFT),
                    ("Playback &Offset…", OFFSET),
                    ("&Check Timing…", CHECK_TIMING),
                ],
            ),
        ];
        for &(title, items) in groups {
            let popup = CreatePopupMenu();
            for &(label, id) in items {
                AppendMenuW(
                    popup,
                    if id == 0 { MF_SEPARATOR } else { MF_STRING },
                    id as usize,
                    wide(label).as_ptr(),
                );
            }
            AppendMenuW(menu, MF_POPUP, popup as usize, wide(title).as_ptr());
        }
        SetMenu(window, menu);
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let app = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const App).as_ref();
    let Some(app) = app else {
        return DefWindowProcW(window, message, wparam, lparam);
    };
    match message {
        WM_CREATE => {
            install_menu(window);
            match Controls::create(window, app.instance) {
                Ok(controls) => {
                    let _ = app.controls.set(controls);
                    app.configure_font(GetDpiForWindow(window).max(96));
                    if let Some(controls) = app.controls.get() {
                        controls.apply_palette(app.palette.get());
                        controls.style_interactions(app);
                        controls.layout(window, app.dpi.get());
                    }
                    let mut state = app.state.borrow_mut();
                    app.refresh(window, &mut state, true);
                    app.update_playback(&state, true);
                    SetTimer(window, PLAYBACK_TIMER, 29, None);
                    0
                }
                Err(error) => {
                    show_error(window, &error);
                    -1
                }
            }
        }
        WM_GETMINMAXINFO => {
            let limits = &mut *(lparam as *mut MINMAXINFO);
            limits.ptMinTrackSize.x = 820 * app.dpi.get() as i32 / 96;
            limits.ptMinTrackSize.y = 540 * app.dpi.get() as i32 / 96;
            0
        }
        WM_DPICHANGED => {
            let frame = &*(lparam as *const RECT);
            app.configure_font((wparam as u32 & 0xffff).max(96));
            SetWindowPos(
                window,
                null_mut(),
                frame.left,
                frame.top,
                frame.right - frame.left,
                frame.bottom - frame.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            0
        }
        WM_SIZE => {
            if let Some(controls) = app.controls.get() {
                controls.layout(window, app.dpi.get());
            }
            0
        }
        WM_PAINT => {
            app.paint(window);
            0
        }
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
            app.control_colors(wparam as HDC, lparam as HWND)
        }
        WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
            let palette = Palette::current();
            app.palette.set(palette);
            if let Some(controls) = app.controls.get() {
                controls.apply_palette(palette);
            }
            RedrawWindow(window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
            DefWindowProcW(window, message, wparam, lparam)
        }
        WM_DRAWITEM if wparam == LYRICS as usize => {
            app.draw_lyric(&*(lparam as *const DRAWITEMSTRUCT));
            1
        }
        WM_DRAWITEM if (*(lparam as *const DRAWITEMSTRUCT)).CtlType == ODT_BUTTON => {
            app.draw_button(&*(lparam as *const DRAWITEMSTRUCT));
            1
        }
        WM_TIMER if wparam == PLAYBACK_TIMER => {
            if let Ok(mut state) = app.state.try_borrow_mut() {
                let ready = state.playback.ready();
                if state.playback.poll() {
                    if !state.playback.seekable() {
                        state.scrubbing = None;
                    }
                    app.update_playback(&state, false);
                    if ready != state.playback.ready() {
                        app.update_actions(window, &state);
                    }
                }
            }
            0
        }
        WM_HSCROLL
            if app
                .controls
                .get()
                .is_some_and(|controls| lparam == controls.seek as isize) =>
        {
            app.seekbar_changed((wparam & 0xffff) as u32);
            0
        }
        WM_COMMAND => {
            if matches!(wparam as u16, TEXT | START)
                && matches!((wparam >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS)
            {
                let layout = Layout::new(window, app.dpi.get());
                let field = if wparam as u16 == TEXT {
                    layout.text
                } else {
                    layout.start
                };
                InvalidateRect(window, &field, 0);
            }
            if let Err(error) = app.command(window, wparam as u16, (wparam >> 16) as u16) {
                show_error(window, &error);
            }
            0
        }
        WM_NOTIFY
            if wparam == usize::from(SEEK) && (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW =>
        {
            crate::appearance::draw_seek(
                &*(lparam as *const NMCUSTOMDRAW),
                app.palette.get(),
                app.dpi.get(),
            )
        }
        WM_NOTIFY if wparam == usize::from(DETAILS) => {
            let header = &*(lparam as *const NMHDR);
            if header.code == NM_DBLCLK {
                let activated = &*(lparam as *const NMITEMACTIVATE);
                if activated.iItem >= 0 {
                    PostMessageW(window, WM_COMMAND, EDIT_WORD.into(), 0);
                }
            }
            0
        }
        WM_CLOSE => {
            if let Err(error) = app.command(window, EXIT, 0) {
                show_error(window, &error);
            }
            0
        }
        WM_DESTROY => {
            KillTimer(window, PLAYBACK_TIMER);
            PostQuitMessage(0);
            0
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            DefWindowProcW(window, message, wparam, lparam)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

pub fn run(path: Option<PathBuf>, audio: Option<PathBuf>) -> Result<(), String> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let app = App::new()?;
    let window = app.create_window()?;
    unsafe {
        ShowWindow(window, SW_SHOW);
        UpdateWindow(window);
    }
    if audio.is_some() || path.is_some() {
        let document = match path.as_deref() {
            Some(path) if audio.is_some() && crate::lyric_source::is_lrc(path) => {
                EditorDocument::import_lrc(path)
            }
            Some(path) => EditorDocument::open(path),
            None => Ok(EditorDocument::new()),
        };
        match document {
            Ok(document) => app.set_document(window, &mut app.state.borrow_mut(), document, audio),
            Err(error) => show_error(window, &error),
        }
    }
    let mut shortcuts = [
        (b'N', NEW, false),
        (b'O', OPEN, false),
        (b'O', OPEN_AUDIO, true),
        (b'S', SAVE, false),
        (b'S', SAVE_AS, true),
        (b'Z', UNDO, false),
        (b'Y', REDO, false),
        (b'F', FIND, false),
        (b'H', REPLACE, false),
        (b'B', BOLD, false),
        (b'I', ITALIC, false),
        (b'U', UNDERLINE, false),
        (0x2d, ADD, false),
        (13, APPLY, false),
    ]
    .map(|(key, cmd, shift)| ACCEL {
        fVirt: FVIRTKEY | FCONTROL | if shift { FSHIFT } else { 0 },
        key: key as u16,
        cmd,
    })
    .to_vec();
    shortcuts.push(ACCEL {
        fVirt: FVIRTKEY,
        key: 0x72,
        cmd: FIND_NEXT,
    });
    let shortcuts = unsafe { CreateAcceleratorTableW(shortcuts.as_ptr(), shortcuts.len() as i32) };
    let mut message: MSG = unsafe { zeroed() };
    let result = loop {
        match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
            0 => break Ok(()),
            -1 => {
                unsafe {
                    DestroyWindow(window);
                }
                break Err(native_error(
                    "The editor could not process a Windows message",
                ));
            }
            _ => unsafe {
                if TranslateAcceleratorW(window, shortcuts, &message) == 0
                    && IsDialogMessageW(window, &message) == 0
                {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            },
        }
    };
    unsafe {
        DestroyAcceleratorTable(shortcuts);
    }
    result
}
