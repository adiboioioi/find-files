use crate::win::{self, Root, wide};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR, GetLastError, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
};

pub(crate) struct Change {
    pub root: Arc<Root>,
    pub path: PathBuf,
    pub remove: bool,
}

pub(crate) struct DriveWatch {
    stop: Arc<AtomicBool>,
    stop_event: Arc<OwnedHandle>,
    alive: Arc<AtomicBool>,
}

impl DriveWatch {
    pub fn start(
        root: Root,
        output: mpsc::SyncSender<Change>,
        lost: Arc<AtomicBool>,
        notify: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        // SAFETY: The input path is terminated, and the valid returned handles transfer
        // to OwnedHandle exactly once. The watch does not take exclusive access.
        let (directory, event, stop_event) = unsafe {
            let directory = CreateFileW(
                wide(&root.path).as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                null_mut(),
            );
            if directory == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let directory = OwnedHandle::from_raw_handle(directory);
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let stop_event = CreateEventW(null(), 1, 0, null());
            if stop_event.is_null() {
                return Err(io::Error::last_os_error());
            }
            (
                directory,
                OwnedHandle::from_raw_handle(event),
                Arc::new(OwnedHandle::from_raw_handle(stop_event)),
            )
        };
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let watch = Self {
            stop: Arc::clone(&stop),
            stop_event: Arc::clone(&stop_event),
            alive: Arc::clone(&alive),
        };
        let (started, ready) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let root = Arc::new(root);
            let report = |name: OsString, remove| {
                let change = Change {
                    path: root.path.join(name),
                    root: Arc::clone(&root),
                    remove,
                };
                if output.try_send(change).is_err() {
                    lost.store(true, Ordering::Release);
                }
                notify();
            };
            read_changes(
                directory,
                event,
                &stop_event,
                &stop,
                &lost,
                started,
                &notify,
                report,
            );
            alive.store(false, Ordering::Release);
        });
        ready.recv().map_err(io::Error::other)??;
        Ok(watch)
    }

    pub fn active(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Drop for DriveWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // SAFETY: stop_event is an owned live manual-reset event handle.
        unsafe { SetEvent(self.stop_event.as_raw_handle()) };
    }
}

#[allow(clippy::too_many_arguments)]
fn read_changes(
    directory: OwnedHandle,
    event: OwnedHandle,
    stop_event: &OwnedHandle,
    stop: &AtomicBool,
    lost: &AtomicBool,
    started: mpsc::SyncSender<io::Result<()>>,
    notify: &impl Fn(),
    mut report: impl FnMut(OsString, bool),
) {
    let mut started = Some(started);
    let mut buffer = vec![0u32; 16384];
    let mut overlapped = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..Default::default()
    };
    let handle = directory.as_raw_handle();
    let waits = [event.as_raw_handle(), stop_event.as_raw_handle()];
    // SAFETY: The aligned buffer and OVERLAPPED remain allocated and unmoved through
    // each completion. On shutdown cancellation is drained before either is destroyed.
    unsafe {
        while !stop.load(Ordering::Acquire) {
            ResetEvent(event.as_raw_handle());
            let armed = win::check(ReadDirectoryChangesW(
                handle,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * size_of::<u32>()) as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                null_mut(),
                &mut overlapped,
                None,
            ))
            .or_else(|error| {
                if error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
                    Ok(())
                } else {
                    Err(error)
                }
            });
            let accepted = armed.is_ok();
            let initial = started.is_some();
            if let Some(started) = started.take() {
                let _ = started.send(armed);
            }
            if !accepted {
                if !initial {
                    lost.store(true, Ordering::Release);
                    notify();
                }
                return;
            }
            let wait = WaitForMultipleObjects(2, waits.as_ptr(), 0, INFINITE);
            if wait != WAIT_OBJECT_0 || stop.load(Ordering::Acquire) {
                let mut transferred = 0;
                CancelIoEx(handle, &overlapped);
                GetOverlappedResult(handle, &overlapped, &mut transferred, 1);
                return;
            }
            let mut bytes = 0;
            if GetOverlappedResult(handle, &overlapped, &mut bytes, 0) == 0 {
                let error = GetLastError();
                lost.store(true, Ordering::Release);
                notify();
                if error == ERROR_NOTIFY_ENUM_DIR {
                    continue;
                }
                return;
            }
            let size = bytes as usize;
            if size == 0 || size > buffer.len() * size_of::<u32>() {
                lost.store(true, Ordering::Release);
                notify();
                continue;
            }
            let bytes = std::slice::from_raw_parts(buffer.as_ptr().cast(), size);
            if !decode(bytes, &mut report) {
                lost.store(true, Ordering::Release);
                notify();
            }
        }
    }
}

fn decode(mut bytes: &[u8], mut report: impl FnMut(OsString, bool)) -> bool {
    loop {
        let Some(header) = bytes.get(..12) else {
            return false;
        };
        let number =
            |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        let next = number(0) as usize;
        let action = number(4);
        let size = number(8) as usize;
        if size == 0 || size % 2 != 0 || size > bytes.len() - 12 {
            return false;
        }
        if matches!(
            action,
            FILE_ACTION_ADDED
                | FILE_ACTION_REMOVED
                | FILE_ACTION_RENAMED_OLD_NAME
                | FILE_ACTION_RENAMED_NEW_NAME
        ) {
            let raw = bytes[12..12 + size]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&chunk| u16::from_le_bytes(chunk))
                .collect::<Vec<_>>();
            report(
                OsString::from_wide(&raw),
                matches!(action, FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME),
            );
        }
        if next == 0 {
            return true;
        }
        if next < 12 + size || next > bytes.len() {
            return false;
        }
        bytes = &bytes[next..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_removed_names_and_validates_event_lengths() {
        let mut bytes = [0u8; 14];
        bytes[4] = FILE_ACTION_RENAMED_OLD_NAME as u8;
        bytes[8] = 2;
        bytes[12] = b'x';
        let mut result = Vec::new();
        assert!(decode(&bytes, |path, remove| result.push((path, remove))));
        assert_eq!(result, [(OsString::from("x"), true)]);
        assert!(!decode(&bytes[..13], |_, _| {}));
        bytes[0] = 1;
        assert!(!decode(&bytes, |_, _| {}));
    }
}
