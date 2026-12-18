//! Command-line entry point (`mediacompact.exe`). The tray app is `mediacompact-tray.exe`.
fn main() -> std::process::ExitCode {
    mediacompact::cli::run()
}
