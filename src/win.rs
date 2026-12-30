use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SHParseDisplayName,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_OK, MessageBoxW, SW_SHOWNORMAL,
};

pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub(crate) fn from_wide(text: &[u16]) -> OsString {
    OsString::from_wide(
        text.split(|&character| character == 0)
            .next()
            .unwrap_or_default(),
    )
}

pub(crate) fn check(value: i32) -> io::Result<()> {
    if value != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn hresult(value: i32) -> io::Result<()> {
    if value >= 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(value))
    }
}

pub(crate) fn message(title: &str, text: &str) {
    // SAFETY: Both buffers are terminated and the call completes before either is dropped.
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            wide(title).as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Root {
    pub path: PathBuf,
    pub identity: OsString,
}

pub(crate) fn local_roots() -> Vec<Root> {
    #[cfg(debug_assertions)]
    if let Some(test_root) = std::env::var_os("FIND_FILES_TEST_ROOT") {
        return vec![Root {
            path: PathBuf::from(test_root),
            identity: "test-fixture".into(),
        }];
    }

    let mut roots = Vec::new();
    let mut name = [0u16; 1024];
    // SAFETY: All output buffers below are writable and the supplied element counts match.
    unsafe {
        let cursor = FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32);
        if cursor != INVALID_HANDLE_VALUE {
            loop {
                let mut paths = vec![0; 512];
                let mut required = 0;
                let mut result = GetVolumePathNamesForVolumeNameW(
                    name.as_ptr(),
                    paths.as_mut_ptr(),
                    paths.len() as u32,
                    &mut required,
                );
                if result == 0 && required > paths.len() as u32 && required < 1_048_576 {
                    paths.resize(required as usize, 0);
                    result = GetVolumePathNamesForVolumeNameW(
                        name.as_ptr(),
                        paths.as_mut_ptr(),
                        paths.len() as u32,
                        &mut required,
                    );
                }
                if result != 0 {
                    for alias in paths
                        .split(|&unit| unit == 0)
                        .take_while(|path| !path.is_empty())
                    {
                        let path = PathBuf::from(OsString::from_wide(alias));
                        if local_kind(GetDriveTypeW(wide(&path).as_ptr()))
                            || local_kind(GetDriveTypeW(name.as_ptr()))
                        {
                            roots.push(Root {
                                path,
                                identity: from_wide(&name),
                            });
                        }
                    }
                }
                if FindNextVolumeW(cursor, name.as_mut_ptr(), name.len() as u32) == 0 {
                    break;
                }
            }
            FindVolumeClose(cursor);
        }

        let letters = GetLogicalDrives();
        for letter in b'A'..=b'Z' {
            if letters & (1 << (letter - b'A')) == 0 {
                continue;
            }
            let path = PathBuf::from(format!("{}:\\", char::from(letter)));
            let name = wide(&path);
            if roots.iter().any(|root| root.path == path)
                || !local_kind(GetDriveTypeW(name.as_ptr()))
            {
                continue;
            }
            let mut identity = [0; 128];
            if GetVolumeNameForVolumeMountPointW(
                name.as_ptr(),
                identity.as_mut_ptr(),
                identity.len() as u32,
            ) != 0
            {
                roots.push(Root {
                    path,
                    identity: from_wide(&identity),
                });
            } else {
                let mut serial = 0;
                if GetVolumeInformationW(
                    name.as_ptr(),
                    null_mut(),
                    0,
                    &mut serial,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    0,
                ) != 0
                {
                    roots.push(Root {
                        path,
                        identity: format!("volume-serial-{serial:08x}").into(),
                    });
                }
            }
        }
    }
    roots.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    roots.dedup_by(|left, right| left.path == right.path);
    roots
}

fn local_kind(kind: u32) -> bool {
    // DRIVE_REMOVABLE and DRIVE_FIXED.
    matches!(kind, 2 | 3)
}

pub(crate) fn open_item(path: &Path, reveal: bool) -> io::Result<()> {
    let mut item = wide(path);
    // SAFETY: COM is initialized on this worker thread. String and struct buffers remain valid
    // for synchronous Shell calls, and each successful initialization is balanced below.
    unsafe {
        hresult(CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32))?;
        let result = if reveal {
            let mut pidl = null_mut();
            let parsed = hresult(SHParseDisplayName(
                item.as_ptr(),
                null_mut(),
                &mut pidl,
                0,
                null_mut(),
            ));
            if parsed.is_ok() {
                let selected = hresult(SHOpenFolderAndSelectItems(pidl, 0, null(), 0));
                CoTaskMemFree(pidl.cast::<c_void>());
                selected
            } else {
                parsed
            }
        } else {
            let mut request: SHELLEXECUTEINFOW = std::mem::zeroed();
            request.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
            request.fMask = SEE_MASK_NOASYNC;
            request.lpFile = item.as_mut_ptr();
            request.nShow = SW_SHOWNORMAL;
            check(ShellExecuteExW(&mut request))
        };
        CoUninitialize();
        result
    }
}

pub(crate) fn set_startup(enabled: bool) -> io::Result<()> {
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("Find Files");
    let mut key = null_mut();
    // SAFETY: The key names and optional command are terminated UTF-16. The key is closed
    // exactly once after a successful open or creation.
    unsafe {
        let opened = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        if opened != 0 {
            return Err(io::Error::from_raw_os_error(opened as i32));
        }
        let result = if enabled {
            let command = std::env::current_exe().map(|exe| {
                let mut quoted = OsString::from("\"");
                quoted.push(exe);
                quoted.push("\" --tray");
                wide(quoted)
            });
            command.and_then(|command| {
                let status = RegSetValueExW(
                    key,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                );
                if status == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(status as i32))
                }
            })
        } else {
            let status = RegDeleteValueW(key, name.as_ptr());
            if status == 0 || status == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(status as i32))
            }
        };
        RegCloseKey(key);
        result
    }
}

pub(crate) fn box_error(owner: HWND, text: &str) {
    // SAFETY: The owner belongs to the UI thread and both buffers are valid for the call.
    unsafe {
        MessageBoxW(
            owner,
            wide(text).as_ptr(),
            wide("Find Files").as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}
