use crate::win::{self, wide};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_SHIFT};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Settings {
    pub hotkey: String,
    pub exclusions: Vec<PathBuf>,
    pub startup: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: "Ctrl+Alt+Space".into(),
            exclusions: Vec::new(),
            startup: false,
        }
    }
}

pub(crate) struct Hotkey {
    pub modifiers: u32,
    pub key: u32,
    pub label: String,
}

pub(crate) fn parse_hotkey(text: &str) -> Option<Hotkey> {
    let mut components = text.split('+').map(str::trim).collect::<Vec<_>>();
    let key_text = components.pop()?.to_ascii_uppercase();
    let mut modifiers = 0;
    for component in components {
        let next = match component.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            _ => return None,
        };
        if modifiers & next != 0 {
            return None;
        }
        modifiers |= next;
    }
    if modifiers & (MOD_CONTROL | MOD_ALT) == 0 {
        return None;
    }
    let (key, key_label) = match key_text.as_str() {
        "SPACE" => (0x20, "Space".into()),
        _ if key_text.len() == 1 => {
            let byte = key_text.as_bytes()[0];
            if !byte.is_ascii_alphanumeric() {
                return None;
            }
            (u32::from(byte), key_text)
        }
        _ => {
            let number = key_text.strip_prefix('F')?.parse::<u32>().ok()?;
            if !(1..=24).contains(&number) || number == 12 {
                return None;
            }
            (0x6f + number, format!("F{number}"))
        }
    };
    let mut label = String::new();
    for (flag, name) in [
        (MOD_CONTROL, "Ctrl+"),
        (MOD_ALT, "Alt+"),
        (MOD_SHIFT, "Shift+"),
    ] {
        if modifiers & flag != 0 {
            label.push_str(name);
        }
    }
    label.push_str(&key_label);
    Some(Hotkey {
        modifiers,
        key,
        label,
    })
}

pub(crate) fn data_dir() -> io::Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Local app data is unavailable"))?;
    let directory = PathBuf::from(local).join("Find Files");
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

pub(crate) const MAX_EXCLUSIONS: usize = 4096;

pub(crate) fn local_exclusion(path: &Path) -> io::Result<PathBuf> {
    use std::path::{Component, Prefix};
    let valid_drive = matches!(path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)));
    if !valid_drive
        || !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
        || path
            .to_string_lossy()
            .contains(['\0', '\r', '\n', '*', '?', '"', '<', '>', '|'])
        || path.components().any(|c| {
            matches!(c, Component::Normal(part)
            if part.to_string_lossy().ends_with([' ', '.']) || part.to_string_lossy().contains(':'))
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid local exclusion path",
        ));
    }
    Ok(path.components().collect())
}

pub(crate) fn read_settings(directory: &Path) -> io::Result<Settings> {
    let bytes = match fs::read(directory.join("settings.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(error) => return Err(error),
    };
    let mut settings: Settings =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
    if settings.exclusions.len() > MAX_EXCLUSIONS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Too many exclusions",
        ));
    }
    for path in &mut settings.exclusions {
        *path = local_exclusion(path)?;
    }
    settings.hotkey = parse_hotkey(&settings.hotkey)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid saved shortcut"))?
        .label;
    Ok(settings)
}

pub(crate) fn save_settings(directory: &Path, settings: &Settings) -> io::Result<()> {
    write_atomic(&directory.join("settings.json"), |output| {
        serde_json::to_writer_pretty(output, settings).map_err(io::Error::other)
    })
}

pub(crate) fn write_atomic(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = path.with_extension(format!("{}-{id}.new", std::process::id()));
    let output = File::create_new(&temporary)?;
    let write_result = (|| {
        let mut file = BufWriter::new(output);
        write(&mut file)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        Ok::<(), io::Error>(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    let source = wide(&temporary);
    let destination = wide(path);
    let mut last_error = None;
    for attempt in 1u64..=5 {
        // SAFETY: Both arguments are terminated wide strings valid until the call returns.
        match win::check(unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let retryable = matches!(error.raw_os_error(), Some(5 | 32));
                last_error = Some(error);
                if !retryable || attempt == 5 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25 * attempt));
            }
        }
    }
    let _ = fs::remove_file(&temporary);
    Err(last_error.unwrap_or_else(|| io::Error::other("Atomic replace failed")))
}

pub(crate) fn write_wide(output: &mut impl Write, value: &std::ffi::OsStr) -> io::Result<()> {
    let words = value.encode_wide().collect::<Vec<_>>();
    output.write_all(&(words.len() as u32).to_le_bytes())?;
    let bytes = words
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    output.write_all(&bytes)
}

pub(crate) fn read_u32(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

pub(crate) fn read_wide(input: &mut impl Read) -> io::Result<OsString> {
    let length = read_u32(input)? as usize;
    if length > 32768 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid path length",
        ));
    }
    let mut bytes = vec![0; length * 2];
    input.read_exact(&mut bytes)?;
    let words = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&word| u16::from_le_bytes(word))
        .collect::<Vec<_>>();
    if words.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Embedded NUL in path",
        ));
    }
    Ok(OsString::from_wide(&words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rebindable_keys_and_rejects_reserved_values() {
        let hotkey = parse_hotkey("alt + ctrl + space").unwrap();
        assert_eq!(hotkey.label, "Ctrl+Alt+Space");
        assert_eq!(hotkey.key, 32);
        assert!(parse_hotkey("Ctrl+F24").is_some());
        for key in [
            "Shift+M",
            "Win+S",
            "Ctrl+F12",
            "Ctrl+Ctrl+A",
            "Ctrl+",
            "Ctrl+é",
        ] {
            assert!(parse_hotkey(key).is_none(), "{key}");
        }
    }

    #[test]
    fn preserves_raw_windows_path_units() {
        let path = OsString::from_wide(&[67, 58, 92, 0xd800, 246]);
        let mut buffer = Vec::new();
        write_wide(&mut buffer, &path).unwrap();
        assert_eq!(read_wide(&mut buffer.as_slice()).unwrap(), path);
    }

    #[test]
    fn write_atomic_overwrites_existing_file() {
        let base = std::env::temp_dir().join(format!("ff-atomic-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&base);
        let target = base.join("sample.json");
        write_atomic(&target, |w| w.write_all(b"first")).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "first");
        write_atomic(&target, |w| w.write_all(b"second")).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "second");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn settings_keep_exclusions_with_utf8_bom() {
        let dir = std::env::temp_dir().join(format!("ff-bom-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            b"\xef\xbb\xbf{\"exclusions\":[\"C:\\\\Private\"]}",
        )
        .unwrap();
        assert_eq!(
            read_settings(&dir).unwrap().exclusions,
            [PathBuf::from(r"C:\Private")]
        );
    }

    #[test]
    fn malformed_settings_cannot_silently_enable_all_drives() {
        let dir = std::env::temp_dir().join(format!("ff-invalid-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for bad in [
            "{",
            r#"{"exclusions":["relative"]}"#,
            r#"{"hotkey":"Shift"}"#,
        ] {
            fs::write(dir.join("settings.json"), bad).unwrap();
            assert!(read_settings(&dir).is_err());
        }
        assert_eq!(
            local_exclusion(Path::new("C:/docs//./private"))
                .unwrap()
                .as_os_str(),
            r"C:\docs\private"
        );
        assert!(local_exclusion(Path::new(r"C:\docs\..\private")).is_err());
        assert!(local_exclusion(Path::new(r"\\remote\folder")).is_err());
        assert!(read_wide(&mut &[1, 0, 0, 0, 0, 0][..]).is_err());
    }
}
