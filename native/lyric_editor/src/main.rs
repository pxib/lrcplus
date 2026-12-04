#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    if let Err(error) = launch() {
        lrcplus_lyric_editor::report_error("LRCPlus Lyric Editor", &error);
    }
}

#[cfg(windows)]
fn launch() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let mut path = None;
    let mut audio = None;
    while let Some(arg) = args.next() {
        if arg == "--audio" && audio.is_none() {
            audio = Some(
                args.next()
                    .ok_or("Choose an audio file after --audio.")?
                    .into(),
            );
        } else if path.is_none() {
            path = Some(arg.into());
        } else {
            return Err("Use lrcplus-lyric-editor [--audio audio-file] [lyric-file].".into());
        }
    }
    lrcplus_lyric_editor::run_editor(path, audio)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The LRCPlus Lyric Editor requires Windows.");
}
