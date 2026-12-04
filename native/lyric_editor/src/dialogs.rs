use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Controls::EM_SETSEL;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::win32::get_text;

const FIRST_FIELD: u16 = 200;
const BUTTON: u16 = 0x80;
const EDIT: u16 = 0x81;
const STATIC: u16 = 0x82;

struct Fields {
    count: usize,
    result: Vec<String>,
}

pub fn prompt(
    instance: HINSTANCE,
    owner: HWND,
    title: &str,
    fields: &[(&str, &str)],
    accept: &str,
) -> Result<Option<Vec<String>>, String> {
    let mut template = Vec::new();
    dword(
        &mut template,
        WS_POPUP
            | WS_CAPTION
            | WS_SYSMENU
            | DS_MODALFRAME as u32
            | DS_CENTER as u32
            | DS_SETFONT as u32,
    );
    dword(&mut template, 0);
    let buttons_y = 9 + fields.len() as u16 * 33;
    template.extend([
        (fields.len() * 2 + 2) as u16,
        0,
        0,
        238,
        buttons_y + 24,
        0,
        0,
    ]);
    string(&mut template, title);
    template.push(9);
    string(&mut template, "Segoe UI");
    for (index, &(label, value)) in fields.iter().enumerate() {
        let y = 8 + index as u16 * 33;
        control(&mut template, STATIC, 0, [9, y, 220, 10, 0], label);
        control(
            &mut template,
            EDIT,
            WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            [9, y + 12, 220, 14, FIRST_FIELD + index as u16],
            value,
        );
    }
    control(
        &mut template,
        BUTTON,
        WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        [111, buttons_y, 55, 15, IDOK as u16],
        accept,
    );
    control(
        &mut template,
        BUTTON,
        WS_TABSTOP,
        [174, buttons_y, 55, 15, IDCANCEL as u16],
        "Cancel",
    );
    // The Win32 standard template and each item start at a DWORD boundary.
    template.push(0);
    let aligned: Vec<u32> = template
        .chunks_exact(2)
        .map(|pair| u32::from(pair[0]) | (u32::from(pair[1]) << 16))
        .collect();
    let mut state = Fields {
        count: fields.len(),
        result: Vec::new(),
    };
    let result = unsafe {
        DialogBoxIndirectParamW(
            instance,
            aligned.as_ptr().cast(),
            owner,
            Some(procedure),
            &mut state as *mut Fields as LPARAM,
        )
    };
    match result {
        -1 => Err(format!(
            "Could not open the dialog. {}",
            std::io::Error::last_os_error()
        )),
        value if value == IDOK as isize => Ok(Some(state.result)),
        _ => Ok(None),
    }
}

fn dword(template: &mut Vec<u16>, value: u32) {
    template.extend([value as u16, (value >> 16) as u16]);
}

fn string(template: &mut Vec<u16>, value: &str) {
    template.extend(value.encode_utf16().chain([0]));
}

fn control(template: &mut Vec<u16>, class: u16, style: u32, rect_and_id: [u16; 5], title: &str) {
    if !template.len().is_multiple_of(2) {
        template.push(0);
    }
    dword(template, WS_CHILD | WS_VISIBLE | style);
    dword(template, 0);
    template.extend(rect_and_id);
    template.extend([0xffff, class]);
    string(template, title);
    template.push(0);
}

unsafe extern "system" fn procedure(
    dialog: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam);
            let field = GetDlgItem(dialog, FIRST_FIELD.into());
            SetFocus(field);
            SendMessageW(field, EM_SETSEL, 0, -1);
            0
        }
        WM_COMMAND if wparam as u16 == IDOK as u16 => {
            let state = &mut *(GetWindowLongPtrW(dialog, GWLP_USERDATA) as *mut Fields);
            state.result = (0..state.count)
                .map(|index| get_text(GetDlgItem(dialog, i32::from(FIRST_FIELD) + index as i32)))
                .collect();
            EndDialog(dialog, IDOK as isize);
            1
        }
        WM_COMMAND if wparam as u16 == IDCANCEL as u16 => {
            EndDialog(dialog, IDCANCEL as isize);
            1
        }
        WM_CLOSE => {
            EndDialog(dialog, IDCANCEL as isize);
            1
        }
        _ => 0,
    }
}
