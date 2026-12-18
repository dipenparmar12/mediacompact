//! Tray application (`mediacompact-tray.exe`): a Windows-subsystem program with no console.
//! It also acts as the compression worker when started with the hidden `__worker` argument.
#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    if std::env::args().nth(1).as_deref() == Some(mediacompact::worker::WORKER_ARG) {
        return std::process::ExitCode::from(mediacompact::worker::worker_main());
    }
    std::process::ExitCode::from(mediacompact::app::run_tray() as u8)
}
