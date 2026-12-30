#![windows_subsystem = "windows"]

mod admin;
mod desktop;
mod index;
mod matching;
mod popup;
mod preview;
mod storage;
mod watch;
mod win;

fn main() {
    use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
    // SAFETY: Unavailable drives should return errors to the indexer instead of opening a system dialog.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().as_deref() == Some(std::ffi::OsStr::new("--admin-scan")) {
        if admin::worker(arguments).is_err() {
            std::process::exit(1);
        }
        return;
    }
    if let Err(error) = desktop::run() {
        win::message("Find Files", &error.to_string());
        std::process::exit(1);
    }
}
