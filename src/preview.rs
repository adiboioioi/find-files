use crate::win::{from_wide, wide};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_TYPENAME,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

const MAX_CACHED_ICONS: usize = 64;

pub(crate) struct IconSet {
    pub small: HICON,
    pub large: HICON,
    pub type_name: String,
}

#[derive(Default)]
pub(crate) struct IconCache {
    entries: HashMap<String, IconSet>,
    order: VecDeque<String>,
}

fn cache_key(path: &Path, directory: bool) -> String {
    if directory {
        return "<folder>".to_owned();
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return "<file>".to_owned();
    };
    if ext.is_empty()
        || ext.len() > 16
        || !ext
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return "<file>".to_owned();
    }
    format!(".{}", ext.to_ascii_lowercase())
}

impl IconCache {
    #[allow(dead_code)]
    pub fn get_cached(&self, path: &Path, directory: bool) -> Option<&IconSet> {
        let key = cache_key(path, directory);
        self.entries.get(&key)
    }

    pub fn get(&mut self, path: &Path, directory: bool) -> &IconSet {
        let key = cache_key(path, directory);
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_CACHED_ICONS
                && let Some(oldest) = self.order.pop_front()
                && let Some(evicted) = self.entries.remove(&oldest)
            {
                // SAFETY: Evicted icons are no longer referenced after removal from entries.
                unsafe {
                    if !evicted.small.is_null() {
                        DestroyIcon(evicted.small);
                    }
                    if !evicted.large.is_null() {
                        DestroyIcon(evicted.large);
                    }
                }
            }
            let set = load_shell_icons(&key, directory);
            self.order.push_back(key.clone());
            self.entries.insert(key.clone(), set);
        }
        self.entries.get(&key).expect("icon entry just inserted")
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        for set in self.entries.values() {
            // SAFETY: Icons in this cache are owned exclusively by IconCache.
            unsafe {
                if !set.small.is_null() {
                    DestroyIcon(set.small);
                }
                if !set.large.is_null() {
                    DestroyIcon(set.large);
                }
            }
        }
    }
}

fn load_shell_icons(key: &str, directory: bool) -> IconSet {
    let sample = if directory {
        "folder"
    } else if key == "<file>" {
        "file"
    } else {
        key
    };
    let name = wide(sample);
    let attrs = if directory {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut small_info = SHFILEINFOW::default();
    let mut large_info = SHFILEINFOW::default();
    // SAFETY: SHFILEINFOW matches the struct size passed to SHGetFileInfoW.
    let (small_ok, large_ok) = unsafe {
        let s = SHGetFileInfoW(
            name.as_ptr(),
            attrs,
            &mut small_info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON | SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
        let l = SHGetFileInfoW(
            name.as_ptr(),
            attrs,
            &mut large_info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        );
        (s != 0, l != 0)
    };
    let type_name = if small_ok {
        let raw = from_wide(&small_info.szTypeName).to_string_lossy().into_owned();
        if raw.is_empty() {
            fallback_type(directory)
        } else {
            raw
        }
    } else {
        fallback_type(directory)
    };
    IconSet {
        small: if small_ok { small_info.hIcon } else { null_mut() },
        large: if large_ok { large_info.hIcon } else { null_mut() },
        type_name,
    }
}

fn fallback_type(directory: bool) -> String {
    if directory { "Folder" } else { "File" }.to_owned()
}

#[derive(Clone)]
pub(crate) struct FilePreview {
    pub type_name: String,
    pub size_text: String,
    pub modified_text: String,
}

pub(crate) fn inspect(path: &Path, directory: bool, type_name: &str) -> FilePreview {
    let meta = fs::metadata(path).ok();
    let size_text = if directory {
        "Folder".to_owned()
    } else {
        meta.as_ref()
            .map(|m| format_size(m.len()))
            .unwrap_or_else(|| "—".to_owned())
    };
    let modified_text = meta
        .as_ref()
        .map(|m| format_filetime(m.last_write_time()))
        .unwrap_or_else(|| "—".to_owned());
    FilePreview {
        type_name: type_name.to_owned(),
        size_text,
        modified_text,
    }
}

pub(crate) fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn format_filetime(ticks: u64) -> String {
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    let mut local = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: All pointers are valid stack-allocated SYSTEMTIME/FILETIME values.
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(null_mut(), &utc, &mut local) != 0
    };
    if !ok {
        return "—".to_owned();
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS
        .get(local.wMonth.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("—");
    format!(
        "{month} {}, {:04}, {:02}:{:02}",
        local.wDay, local.wYear, local.wHour, local.wMinute
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_human_sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn normalizes_icon_cache_keys() {
        assert_eq!(cache_key(Path::new(r"C:\Dir"), true), "<folder>");
        assert_eq!(cache_key(Path::new(r"C:\a\report.PDF"), false), ".pdf");
        assert_eq!(cache_key(Path::new(r"C:\a\noext"), false), "<file>");
        assert_eq!(
            cache_key(Path::new(r"C:\a\temp.abcdefghijklmnopq"), false),
            "<file>"
        );
        assert_eq!(cache_key(Path::new(r"C:\a\weird.a$b"), false), "<file>");
    }

    #[test]
    fn icon_cache_is_bounded_to_reduce_gdi_handles() {
        let mut cache = IconCache::default();
        for i in 0..(MAX_CACHED_ICONS + 20) {
            cache.get(Path::new(&format!(r"C:\a\file.x{i:03}")), false);
        }
        assert_eq!(cache.entries.len(), MAX_CACHED_ICONS);
        assert_eq!(cache.order.len(), MAX_CACHED_ICONS);
    }
}
