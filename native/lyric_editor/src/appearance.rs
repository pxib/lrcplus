use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use crate::win32::{get_text, wide};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LRESULT, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    red as u32 | (green as u32) << 8 | (blue as u32) << 16
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub canvas: COLORREF,
    pub paper: COLORREF,
    pub transport: COLORREF,
    pub field: COLORREF,
    pub line: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub accent: COLORREF,
    pub accent_text: COLORREF,
    pub pressed: COLORREF,
    pub selected: COLORREF,
    pub selected_text: COLORREF,
    pub live: COLORREF,
    pub live_text: COLORREF,
    pub disabled: COLORREF,
    pub high_contrast: bool,
}

impl Palette {
    pub fn current() -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            dwFlags: 0,
            lpszDefaultScheme: null_mut(),
        };
        let high_contrast = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&mut contrast as *mut HIGHCONTRASTW).cast(),
                0,
            ) != 0
        } && contrast.dwFlags & HCF_HIGHCONTRASTON != 0;
        if high_contrast {
            let system = |color| unsafe { GetSysColor(color) };
            return Self {
                canvas: system(COLOR_WINDOW),
                paper: system(COLOR_WINDOW),
                transport: system(COLOR_WINDOW),
                field: system(COLOR_WINDOW),
                line: system(COLOR_WINDOWTEXT),
                text: system(COLOR_WINDOWTEXT),
                muted: system(COLOR_WINDOWTEXT),
                accent: system(COLOR_HIGHLIGHT),
                accent_text: system(COLOR_HIGHLIGHTTEXT),
                pressed: system(COLOR_HIGHLIGHT),
                selected: system(COLOR_HIGHLIGHT),
                selected_text: system(COLOR_HIGHLIGHTTEXT),
                live: system(COLOR_INFOBK),
                live_text: system(COLOR_INFOTEXT),
                disabled: system(COLOR_GRAYTEXT),
                high_contrast,
            };
        }
        Self {
            canvas: rgb(243, 245, 251),
            paper: rgb(255, 255, 255),
            transport: rgb(235, 238, 253),
            field: rgb(249, 250, 254),
            line: rgb(218, 224, 239),
            text: rgb(30, 39, 62),
            muted: rgb(83, 96, 125),
            accent: rgb(73, 62, 191),
            accent_text: rgb(255, 255, 255),
            pressed: rgb(54, 44, 149),
            selected: rgb(233, 234, 253),
            selected_text: rgb(53, 44, 141),
            live: rgb(255, 241, 216),
            live_text: rgb(128, 75, 16),
            disabled: rgb(99, 109, 135),
            high_contrast,
        }
    }
}

pub fn scale(dpi: u32, value: i32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

pub fn rect(x: i32, y: i32, width: i32, height: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

pub fn inset(area: RECT, x: i32, y: i32) -> RECT {
    RECT {
        left: area.left + x,
        top: area.top + y,
        right: area.right - x,
        bottom: area.bottom - y,
    }
}

pub struct Layout {
    pub header: RECT,
    pub transport: RECT,
    pub browser: RECT,
    pub editor: RECT,
    pub columns: RECT,
    pub lyrics: RECT,
    pub text: RECT,
    pub timing: RECT,
    pub start: RECT,
    pub details: RECT,
}

impl Layout {
    pub fn new(window: HWND, dpi: u32) -> Self {
        let px = |value| scale(dpi, value);
        let mut area: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(window, &mut area) };
        let margin = px(18);
        let browser = rect(
            margin,
            px(160),
            (area.right * 35 / 100).clamp(px(254), px(410)),
            area.bottom - px(160) - margin,
        );
        let editor = rect(
            browser.right + px(14),
            browser.top,
            area.right - browser.right - px(14) - margin,
            browser.bottom - browser.top,
        );
        let inner = inset(editor, px(15), 0);
        let top = px(224);
        let edit_height = ((editor.bottom - px(331)) * 42 / 100).clamp(px(66), px(235));
        let text = rect(inner.left, top, inner.right - inner.left, edit_height);
        let timing = rect(
            inner.left,
            text.bottom + px(11),
            inner.right - inner.left,
            px(32),
        );
        Self {
            header: rect(0, 0, area.right, px(64)),
            transport: rect(margin, px(76), area.right - margin * 2, px(70)),
            browser,
            editor,
            columns: rect(
                browser.left + px(12),
                top - px(24),
                browser.right - browser.left - px(24),
                px(24),
            ),
            lyrics: rect(
                browser.left + px(12),
                top,
                browser.right - browser.left - px(24),
                browser.bottom - px(42) - top,
            ),
            text,
            timing,
            start: rect(
                inner.left + px(65),
                timing.top,
                px(96),
                timing.bottom - timing.top,
            ),
            details: rect(
                inner.left,
                timing.bottom + px(35),
                inner.right - inner.left,
                editor.bottom - timing.bottom - px(48),
            ),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Fonts {
    pub body: HFONT,
    pub heading: HFONT,
    pub title: HFONT,
    pub editor: HFONT,
    pub time: HFONT,
}

impl Fonts {
    pub fn new(dpi: u32) -> Self {
        let make = |face, size, weight| scaled_font(dpi, face, size, weight);
        Self {
            body: make("Segoe UI", 14, FW_NORMAL),
            heading: make("Segoe UI", 15, FW_SEMIBOLD),
            title: make("Segoe UI", 23, 650),
            editor: make("Segoe UI", 16, FW_NORMAL),
            time: make("Consolas", 14, FW_NORMAL),
        }
    }

    pub fn system() -> Self {
        Self {
            body: null_mut(),
            heading: null_mut(),
            title: null_mut(),
            editor: null_mut(),
            time: null_mut(),
        }
    }

    pub fn destroy(self) {
        for font in [self.body, self.heading, self.title, self.editor, self.time] {
            if !font.is_null() {
                unsafe { DeleteObject(font) };
            }
        }
    }
}

pub fn scaled_font(dpi: u32, face: &str, size: i32, weight: u32) -> HFONT {
    let face = wide(face);
    unsafe {
        CreateFontW(
            -scale(dpi, size),
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(DEFAULT_PITCH),
            face.as_ptr(),
        )
    }
}

pub fn fill(dc: HDC, area: RECT, color: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &area, GetStockObject(DC_BRUSH));
    }
}

pub fn rounded(dc: HDC, area: RECT, radius: i32, color: COLORREF, border: COLORREF) {
    if area.right <= area.left || area.bottom <= area.top {
        return;
    }
    unsafe {
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        let pen = SelectObject(dc, GetStockObject(DC_PEN));
        let old_color = SetDCBrushColor(dc, color);
        let old_border = SetDCPenColor(dc, border);
        RoundRect(
            dc,
            area.left,
            area.top,
            area.right,
            area.bottom,
            radius,
            radius,
        );
        SetDCBrushColor(dc, old_color);
        SetDCPenColor(dc, old_border);
        SelectObject(dc, pen);
        SelectObject(dc, brush);
    }
}

pub fn label(dc: HDC, mut area: RECT, font: HFONT, color: COLORREF, value: &[u16], flags: u32) {
    unsafe {
        let object = if font.is_null() {
            GetStockObject(DEFAULT_GUI_FONT)
        } else {
            font
        };
        let old = SelectObject(dc, object);
        let original = SetTextColor(dc, color);
        let mode = SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(
            dc,
            value.as_ptr(),
            value.len() as i32,
            &mut area,
            DT_SINGLELINE | DT_VCENTER | flags,
        );
        SetBkMode(dc, mode);
        SetTextColor(dc, original);
        SelectObject(dc, old);
    }
}

pub fn draw_button(
    draw: &DRAWITEMSTRUCT,
    p: Palette,
    dpi: u32,
    outer: COLORREF,
    primary: bool,
    play_button: bool,
) {
    let disabled = draw.itemState & ODS_DISABLED != 0;
    let pushed = draw.itemState & ODS_SELECTED != 0;
    let focused = draw.itemState & ODS_FOCUS != 0;
    let px = |v| scale(dpi, v);
    fill(draw.hDC, draw.rcItem, outer);

    let mut cursor: POINT = unsafe { zeroed() };
    let hot = !disabled
        && unsafe { GetCursorPos(&mut cursor) != 0 && WindowFromPoint(cursor) == draw.hwndItem };
    let (background, border, ink) = if disabled {
        (p.field, p.line, p.disabled)
    } else if primary {
        let background = if pushed || hot { p.pressed } else { p.accent };
        (background, background, p.accent_text)
    } else if pushed || hot {
        (p.selected, p.accent, p.selected_text)
    } else {
        (p.paper, p.line, p.text)
    };
    rounded(draw.hDC, draw.rcItem, px(9), background, border);
    let mut text = get_text(draw.hwndItem);
    if play_button {
        text = if text == "Pause" {
            "Ⅱ  Pause".into()
        } else {
            "▶  Play".into()
        };
    }
    let text = wide(&text);
    let font = unsafe { SendMessageW(draw.hwndItem, WM_GETFONT, 0, 0) } as _;
    let hide_mnemonics =
        unsafe { SendMessageW(draw.hwndItem, WM_QUERYUISTATE, 0, 0) } as u32 & UISF_HIDEACCEL != 0;
    let flags = if hide_mnemonics || draw.itemState & ODS_NOACCEL != 0 {
        DT_HIDEPREFIX
    } else {
        0
    };
    label(
        draw.hDC,
        inset(draw.rcItem, px(4), 0),
        font,
        ink,
        &text[..text.len() - 1],
        DT_CENTER | flags,
    );
    if focused {
        unsafe { DrawFocusRect(draw.hDC, &inset(draw.rcItem, px(3), px(3))) };
    }
}

pub fn draw_seek(item: &NMCUSTOMDRAW, p: Palette, dpi: u32) -> LRESULT {
    if p.high_contrast {
        return CDRF_DODEFAULT as LRESULT;
    }
    let dc = item.hdc;
    let px = |v| scale(dpi, v);
    let seek = item.hdr.hwndFrom;
    match item.dwDrawStage {
        CDDS_PREPAINT => (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
        CDDS_ITEMPREPAINT => {
            let mut thumb: RECT = unsafe { zeroed() };
            unsafe { SendMessageW(seek, TBM_GETTHUMBRECT, 0, &mut thumb as *mut RECT as isize) };
            let x = (thumb.left + thumb.right) / 2;
            let y = (thumb.top + thumb.bottom) / 2;
            let enabled = unsafe { IsWindowEnabled(seek) } != 0;
            let accent = if enabled { p.accent } else { p.disabled };
            match item.dwItemSpec as u32 {
                TBCD_CHANNEL => {
                    let left = item.rc.left + px(3);
                    let right = item.rc.right - px(3);
                    let bar = rect(left, y - px(2), right - left, px(5));
                    rounded(dc, bar, px(4), p.line, p.line);
                    if enabled {
                        rounded(
                            dc,
                            RECT {
                                right: x.clamp(left, right.max(left)),
                                ..bar
                            },
                            px(4),
                            accent,
                            accent,
                        );
                    }
                }
                TBCD_THUMB => {
                    let dot = rect(x - px(6), y - px(6), px(13), px(13));
                    rounded(dc, dot, px(13), accent, accent);
                }
                _ => {}
            }
            CDRF_SKIPDEFAULT as LRESULT
        }
        CDDS_POSTPAINT => {
            if unsafe { GetFocus() } == seek {
                unsafe { DrawFocusRect(dc, &inset(item.rc, 1, 1)) };
            }
            CDRF_DODEFAULT as LRESULT
        }
        _ => CDRF_DODEFAULT as LRESULT,
    }
}
