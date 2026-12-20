//! Tray application (`mediacompact-tray.exe`): a Windows-subsystem program with no console.
//! It also acts as the compression worker when started with the hidden `__worker` argument.
#![windows_subsystem = "windows"]

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(mediacompact::worker::WORKER_ARG) {
        return std::process::ExitCode::from(mediacompact::worker::worker_main());
    }
    if args.first().map(String::as_str) == Some("--context") {
        return std::process::ExitCode::from(
            mediacompact::app::context_menu::launch(&args[1..]) as u8,
        );
    }
    std::process::ExitCode::from(mediacompact::app::run_tray() as u8)
}
