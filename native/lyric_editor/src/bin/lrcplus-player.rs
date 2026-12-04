#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    if let Err(error) =
        lrcplus_lyric_editor::run_player(std::env::args_os().skip(1).map(Into::into).collect())
    {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("LRCPlus")
            .set_description(error)
            .show();
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The LRCPlus player requires Windows.");
}
