use crate::matching::{self, Cursor, Entry, Filter, Query, Ranked};
use crate::storage::{read_u32, read_wide, write_atomic, write_wide};
use crate::watch::{Change, DriveWatch};
use crate::win::{self, Root, wide};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::*;

const MAX_RESULTS: usize = 100;
const BATCH: usize = 1024;
const FORMAT: &[u8; 8] = b"FFIDX001";
const MAX_CACHE_ENTRIES: u32 = 20_000_000;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PathKey(String);

impl PathKey {
    fn new(path: &Path) -> Self {
        let mut s = path.to_string_lossy().replace('/', "\\").to_lowercase();
        // Trim trailing backslashes except for a drive root like "c:\".
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
        Self(s)
    }
}

// All offsets refer to complete names in the owning folder's byte pool.
// Store original Windows spelling only if the folded bytes differ.
#[derive(Clone, Copy)]
struct Record {
    signature: u64,
    start: usize,
    prefix: u32,
    state: u32,
}

// Common filename lengths fit in two bytes. Longer names and alternate
// spellings use the extended header without imposing a path length limit.
fn append_name(bytes: &mut Vec<u8>, folded: &str, raw: &[u8]) {
    if folded.len() < 255 && raw.len() < 255 {
        bytes.extend_from_slice(&[folded.len() as u8, raw.len() as u8]);
    } else {
        bytes.push(255);
        bytes.extend_from_slice(&(folded.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    }
    bytes.extend_from_slice(folded.as_bytes());
    bytes.extend_from_slice(raw);
}

impl Record {
    #[inline]
    fn bounds(self, bytes: &[u8]) -> (usize, usize, usize) {
        let tail = &bytes[self.start..];
        let (header, folded, raw) = if tail[0] != 255 {
            (2, tail[0] as usize, tail[1] as usize)
        } else {
            (
                9,
                u32::from_le_bytes(tail[1..5].try_into().unwrap()) as usize,
                u32::from_le_bytes(tail[5..9].try_into().unwrap()) as usize,
            )
        };
        let begin = self.start + header;
        (begin, begin + folded, begin + folded + raw)
    }

    fn len(self, bytes: &[u8]) -> usize {
        self.bounds(bytes).2 - self.start
    }

    fn name(self, bytes: &[u8]) -> &str {
        let (begin, end, _) = self.bounds(bytes);
        // SAFETY: append_name writes a complete UTF-8 string. Compaction
        // copies the header and both strings together without editing them.
        unsafe { std::str::from_utf8_unchecked(&bytes[begin..end]) }
    }

    fn original(self, bytes: &[u8]) -> &OsStr {
        let (begin, end, raw_end) = self.bounds(bytes);
        // SAFETY: the folded string is valid UTF-8, and the optional raw
        // string comes from one complete OsStr::as_encoded_bytes() call in
        // this process. No packed offsets or headers are read from disk.
        let data = if end == raw_end {
            &bytes[begin..end]
        } else {
            &bytes[end..raw_end]
        };
        unsafe { OsStr::from_encoded_bytes_unchecked(data) }
    }

    fn directory(self) -> bool {
        self.state & matching::DIRECTORY != 0
    }

    fn filter(self, parent: u64) -> Filter {
        Filter {
            name: self.signature,
            parent,
            prefix: self.prefix,
        }
    }
}

struct Folder {
    key: Arc<str>,
    path: Box<Path>,
    signature: u64,
    alternate_parent: bool,
    flags: u32,

    rows: Vec<Record>,
    bytes: Vec<u8>,
    unused: usize,
}

impl Folder {
    fn entry(&self, row: Record) -> Entry<'_> {
        Entry {
            name: row.name(&self.bytes),
            parent: &self.key,
            filter: row.filter(self.signature),
            flags: row.state,
        }
    }

    fn build(&self, row: Record, path: &mut PathBuf) {
        path.clear();
        path.push(&self.path);
        path.push(row.original(&self.bytes));
    }

    fn find(&self, name: &str) -> Result<usize, usize> {
        self.rows
            .binary_search_by(|row| row.name(&self.bytes).cmp(name))
    }

    fn insert(
        &mut self,
        path: &Path,
        directory: bool,
        scan: u64,
        filter: &mut FolderFilter,
    ) -> bool {
        let leaf = path.file_name().unwrap_or(path.as_os_str());
        let name = leaf.to_string_lossy().to_lowercase();
        let original = if path.parent().map(Path::as_os_str) == Some(self.path.as_os_str()) {
            leaf
        } else {
            // Preserve a different spelling of the same parent, e.g. after a case-only rename.
            self.alternate_parent = true;
            path.as_os_str()
        };
        let slot = self.find(&name);
        // Four low bits store type and visibility. Older scan stamps are removed after each full pass.
        let state = (scan as u32) << 4 | matching::flags(&self.key, &name, directory);
        if let Ok(i) = slot {
            let row = &mut self.rows[i];
            if row.original(&self.bytes) == original {
                row.state = state;
                return false;
            }
            self.unused += row.len(&self.bytes);
        }
        let raw = if name.as_bytes() == original.as_encoded_bytes() {
            &[][..]
        } else {
            original.as_encoded_bytes()
        };
        let record = Record {
            signature: matching::signature(&name),
            prefix: matching::prefix(&name),
            start: self.bytes.len(),
            state,
        };
        filter.prefixes |= matching::prefix_bit(record.prefix & 0xff)
            | matching::prefix_bit(record.prefix & 0xffff)
            | matching::prefix_bit(record.prefix & 0xffffff)
            | matching::prefix_bit(record.prefix);
        filter.pairs |= matching::pairs(&name);
        filter.letters |= record.signature;
        let needed = name.len()
            + raw.len()
            + if name.len().max(raw.len()) < 255 {
                2
            } else {
                9
            };
        if self.bytes.capacity() - self.bytes.len() < needed {
            self.bytes.reserve_exact(needed.max(self.bytes.len() / 4));
        }
        append_name(&mut self.bytes, &name, raw);
        match slot {
            Ok(i) => {
                self.rows[i] = record;
                self.compact();
                false
            }
            Err(i) => {
                if self.rows.len() == self.rows.capacity() {
                    self.rows.reserve_exact((self.rows.len() / 4).max(1));
                }
                self.rows.insert(i, record);
                true
            }
        }
    }

    fn compact(&mut self) {
        if self.unused > self.bytes.len() / 4 {
            let mut bytes = Vec::with_capacity(self.bytes.len() - self.unused);
            for row in &mut self.rows {
                let start = bytes.len();
                bytes.extend_from_slice(&self.bytes[row.start..row.start + row.len(&self.bytes)]);
                row.start = start;
            }
            self.bytes = bytes;
            self.unused = 0;
        }
        if self.rows.capacity() > self.rows.len() * 2 {
            self.rows.shrink_to_fit();
        }
    }
}

// Contiguous summaries let the search skip an entire folder before touching
// its rows. Deletions can leave extra bits, never hide a surviving match.
struct FolderFilter {
    prefixes: u64,
    pairs: u64,
    letters: u64,
}

#[derive(Default)]
struct Records {
    slots: BTreeMap<Arc<str>, usize>,
    folders: Vec<Folder>,
    filters: Vec<FolderFilter>,
    count: usize,
}

fn split_key(key: &PathKey) -> (&str, &str) {
    let s = &key.0;
    match s.rfind('\\') {
        Some(i) => (&s[..if i == 2 { 3 } else { i }], &s[i + 1..]),
        None => ("", s),
    }
}

impl Records {
    fn len(&self) -> usize {
        self.count
    }

    fn get(&self, key: &PathKey) -> Option<Record> {
        let (parent, name) = split_key(key);
        let folder = &self.folders[*self.slots.get(parent)?];
        Some(folder.rows[folder.find(name).ok()?])
    }

    fn folder(&mut self, path: &Path) -> usize {
        let key = PathKey::new(path).0;
        if let Some(&i) = self.slots.get(key.as_str()) {
            return i;
        }
        let key: Arc<str> = key.into();
        let i = self.folders.len();
        self.slots.insert(key.clone(), i);
        let signature = matching::signature(&key);
        self.filters.push(FolderFilter {
            prefixes: 0,
            pairs: matching::pairs(&key),
            letters: signature,
        });
        self.folders.push(Folder {
            alternate_parent: false,
            flags: matching::flags(&key, "", false),
            signature,
            key,
            path: path.into(),
            rows: Vec::with_capacity(1),
            bytes: Vec::new(),
            unused: 0,
        });
        i
    }

    fn drop_folder(&mut self, slot: usize) {
        self.filters.swap_remove(slot);
        let old = self.folders.swap_remove(slot);
        self.count -= old.rows.len();
        self.slots.remove(&old.key);
        if let Some(moved) = self.folders.get(slot) {
            *self.slots.get_mut(&moved.key).unwrap() = slot;
        }
    }

    fn remove_subtree(&mut self, key: &PathKey) {
        let (parent, name) = split_key(key);
        if let Some(&i) = self.slots.get(parent) {
            let folder = &mut self.folders[i];
            if let Ok(j) = folder.find(name) {
                folder.unused += folder.rows.remove(j).len(&folder.bytes);
                self.count -= 1;
                if folder.rows.is_empty() {
                    self.drop_folder(i);
                } else {
                    folder.compact();
                }
            }
        }
        if let Some(&i) = self.slots.get(key.0.as_str()) {
            self.drop_folder(i);
        }
        // Start at the separator so siblings such as "docs.old" cannot end the range.
        let mut prefix = key.0.clone();
        if !prefix.ends_with('\\') {
            prefix.push('\\');
        }
        let prefix: Arc<str> = prefix.into();
        while let Some((child, &i)) = self.slots.range(prefix.clone()..).next() {
            if !child.starts_with(prefix.as_ref()) {
                break;
            }
            self.drop_folder(i);
        }
        if self.folders.capacity() > self.folders.len().saturating_mul(2).max(64) {
            self.folders.shrink_to_fit();
            self.filters.shrink_to_fit();
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&Folder, Record) -> bool) {
        // Walk backwards so a swapped-in folder has already been checked.
        for i in (0..self.folders.len()).rev() {
            let f = &mut self.folders[i];
            let mut out = 0;
            for j in 0..f.rows.len() {
                let row = f.rows[j];
                if keep(f, row) {
                    f.rows[out] = row;
                    out += 1;
                } else {
                    f.unused += row.len(&f.bytes);
                }
            }
            self.count -= f.rows.len() - out;
            f.rows.truncate(out);
            if out == 0 {
                self.drop_folder(i);
            } else {
                f.compact();
            }
        }
        if self.folders.capacity() > self.folders.len() * 2 {
            self.folders.shrink_to_fit();
            self.filters.shrink_to_fit();
        }
    }

    fn retain_paths(&mut self, keep: impl Fn(&Path) -> bool) {
        let mut path = PathBuf::new();
        self.retain(|f, r| {
            f.build(r, &mut path);
            keep(&path)
        });
    }
}

#[derive(Default)]
struct Data {
    normal: Records,
    admin: Records,
    state: Status,
}

#[derive(Clone, Default)]
pub(crate) struct Status {
    pub generation: u64,
    pub indexing: bool,
    pub count: usize,
    pub skipped: usize,
    pub denied: usize,
    pub warning: Option<String>,
}

#[derive(Default)]
pub(crate) struct Catalog(RwLock<Data>);

#[derive(Clone)]
pub(crate) struct ResultRow {
    pub path: PathBuf,
    pub directory: bool,
}

impl Catalog {
    pub fn status(&self) -> Option<Status> {
        self.0.try_read().ok().map(|data| data.state.clone())
    }

    fn change(&self, change: impl FnOnce(&mut Data)) {
        let mut data = self.0.write().unwrap_or_else(|poison| poison.into_inner());
        change(&mut data);
        data.state.generation += 1;
        data.state.count = data.normal.len() + data.admin.len();
    }

    #[cfg(test)]
    pub fn search(&self, text: &str, canceled: impl Fn() -> bool + Sync) -> Vec<ResultRow> {
        self.page(text, None, canceled).0
    }

    pub fn page(
        &self,
        text: &str,
        after: Option<&Cursor>,
        canceled: impl Fn() -> bool + Sync,
    ) -> (Vec<ResultRow>, Option<Cursor>) {
        let query = Query::new(text);
        if query.is_empty() {
            return (Vec::new(), None);
        }
        let data = self.0.read().unwrap_or_else(|poison| poison.into_inner());
        let required = query.required_signature();
        let data = &*data;
        let workers = (data.state.count / 100_000)
            .clamp(1, 8)
            .min(thread::available_parallelism().map_or(1, usize::from));
        // Keep one lookahead per heap to detect another page without dropping ties.
        // Start with the first eighth in storage order for sequential access
        // and early score bounds on rare queries, then reverse the longer tail.
        // walk uses a LIFO stack, so sibling folders usually arrive in descending
        // order. Visit them backwards to fill the heap with early path ties first.
        // Correctness never depends on the order (watch events can append anywhere).
        let next = [AtomicU64::new(0), AtomicU64::new(0)];
        // Once any worker has a full heap, worse scores cannot make the global top 100.
        let shared_bound = std::sync::atomic::AtomicU32::new(u32::MAX);
        let scan = || {
            let mut ranked = Ranked::new(MAX_RESULTS + 1, after);
            for (kind, records) in [&data.normal, &data.admin].into_iter().enumerate() {
                loop {
                    const BLOCK: usize = 128;
                    let start = next[kind].fetch_add(BLOCK as u64, Ordering::Relaxed) as usize;
                    if start >= records.folders.len() {
                        break;
                    }
                    if canceled() {
                        return Ranked::new(MAX_RESULTS + 1, after);
                    }
                    let bound = shared_bound
                        .fetch_min(ranked.worst(), Ordering::Relaxed)
                        .min(ranked.worst());
                    for offset in start..(start + BLOCK).min(records.folders.len()) {
                        // Multi-term searches benefit from sequential reads because
                        // fewer rows survive all terms and tie ordering matters less.
                        let split = if query.single() {
                            records.folders.len() / 8
                        } else {
                            records.folders.len()
                        };
                        let j = if offset < split {
                            offset
                        } else {
                            records.folders.len() - 1 - (offset - split)
                        };
                        let filter = &records.filters[j];
                        if !query.prefix_candidate(filter.prefixes, bound)
                            || required & !filter.letters != 0
                            || !query.folder_candidate(filter.pairs, filter.letters)
                        {
                            continue;
                        }
                        let folder = &records.folders[j];
                        if !query.visible(folder.flags) {
                            continue;
                        }
                        ranked.begin_folder();
                        let mut rows = folder.rows.as_slice();
                        if rows.len() > 16
                            && let Some((lo, hi)) = query.prefix_range(bound)
                        {
                            let first = rows.partition_point(|row| row.prefix.swap_bytes() < lo);
                            rows = &rows[first..];
                            rows =
                                &rows[..rows.partition_point(|row| row.prefix.swap_bytes() <= hi)];
                            if rows.is_empty() {
                                continue;
                            }
                        }
                        let parent_loses_ties = rows.len() > 8
                            && !folder.alternate_parent
                            && ranked.parent_loses(&folder.path);
                        let cutoff = if parent_loses_ties {
                            ranked.worst().saturating_sub(1).min(bound)
                        } else {
                            bound
                        };
                        for (i, &row) in rows.iter().enumerate() {
                            if i != 0 && i & 255 == 0 && canceled() {
                                return Ranked::new(MAX_RESULTS + 1, after);
                            }
                            if !query.candidate(
                                row.filter(if query.single() && ranked.parent_missed() {
                                    0
                                } else {
                                    folder.signature
                                }),
                                required,
                                ranked.worst().min(cutoff),
                            ) {
                                continue;
                            }
                            let entry = folder.entry(row);
                            if kind == 1
                                && let Some(&slot) = data.normal.slots.get(&folder.key)
                                && data.normal.folders[slot].find(entry.name).is_ok()
                            {
                                continue;
                            }
                            ranked.push(&query, &entry, cutoff, |path| folder.build(row, path));
                        }
                    }
                }
            }
            ranked
        };
        let ranked = thread::scope(|scope| {
            let threads = (1..workers)
                .map(|_| thread::Builder::new().spawn_scoped(scope, scan))
                .collect::<Vec<_>>();
            let mut result = scan();
            for handle in threads {
                // Low system resources should slow a search, never drop a partition.
                result.merge(match handle {
                    Ok(handle) => handle.join().expect("search worker panicked"),
                    Err(_) => scan(),
                });
            }
            result
        });
        if canceled() {
            return (Vec::new(), None);
        }
        let mut hits = ranked.sorted();
        let next = if hits.len() > MAX_RESULTS {
            hits.pop();
            hits.last().cloned()
        } else {
            None
        };
        let rows = hits
            .into_iter()
            .filter_map(|(_, path)| {
                let key = PathKey::new(&path);
                let record = data.normal.get(&key).or_else(|| data.admin.get(&key))?;
                Some(ResultRow {
                    path,
                    directory: record.directory(),
                })
            })
            .collect();
        (rows, next)
    }

    pub fn clear_admin(&self) {
        self.change(|data| data.admin = Records::default());
    }

    pub fn add_admin(&self, session: &AtomicBool, entries: Vec<(PathBuf, bool)>) {
        self.change(|data| {
            if session.load(Ordering::Acquire) {
                insert(
                    &mut data.admin,
                    entries
                        .into_iter()
                        .filter(|(path, _)| data.normal.get(&PathKey::new(path)).is_none()),
                    0,
                );
            }
        });
    }
}

fn insert(map: &mut Records, entries: impl IntoIterator<Item = (PathBuf, bool)>, scan: u64) {
    let mut slot: Option<usize> = None;
    for (path, directory) in entries {
        let parent = path.parent().unwrap_or(&path);
        let i = match slot {
            Some(i) if map.folders[i].path.as_os_str() == parent.as_os_str() => i,
            _ => map.folder(parent),
        };
        slot = Some(i);
        if map.folders[i].insert(&path, directory, scan, &mut map.filters[i]) {
            map.count += 1;
        }
    }
}

#[derive(Clone)]
pub(crate) struct Exclusions {
    wide: Vec<Vec<u16>>,
    lower: Vec<String>,
    has_non_ascii: bool,
}

impl Exclusions {
    pub fn new(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut wide_list = Vec::new();
        let mut lower_list = Vec::new();
        let mut has_non_ascii = false;
        for path in paths {
            let norm = normalize_wide(&path);
            if norm.is_empty() {
                continue;
            }
            if norm.iter().any(|&u| u >= 0x80) {
                has_non_ascii = true;
            }
            let lower = path
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase();
            wide_list.push(norm);
            lower_list.push(lower);
        }
        Self {
            wide: wide_list,
            lower: lower_list,
            has_non_ascii,
        }
    }

    /// Zero-allocation case-insensitive prefix match for pure ASCII paths, falling back
    /// to full Unicode case folding when either the path or any exclusion contains non-ASCII.
    pub fn contains(&self, path: &Path) -> bool {
        if self.wide.is_empty() {
            return false;
        }
        let path_has_non_ascii = path.as_os_str().encode_wide().any(|u| u >= 0x80);
        if self.has_non_ascii || path_has_non_ascii {
            let norm = path
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase();
            return self.lower.iter().any(|excluded| {
                norm == *excluded
                    || norm
                        .strip_prefix(excluded)
                        .is_some_and(|suffix| suffix.starts_with('\\'))
            });
        }
        self.wide.iter().any(|excluded| {
            let mut units = path.as_os_str().encode_wide().map(fold_wide);
            for &want in excluded {
                match units.next() {
                    Some(got) if got == want => {}
                    _ => return false,
                }
            }
            matches!(units.next(), None | Some(0x5c)) // end or '\\'
        })
    }
}

#[inline]
fn fold_wide(ch: u16) -> u16 {
    if ch == 0x2f {
        // '/' -> '\\'
        0x5c
    } else if (0x41..=0x5a).contains(&ch) {
        // ASCII 'A'..='Z' -> 'a'..='z'
        ch + 32
    } else {
        ch
    }
}

fn normalize_wide(path: &Path) -> Vec<u16> {
    let mut out: Vec<u16> = path.as_os_str().encode_wide().map(fold_wide).collect();
    while out.last() == Some(&0x5c) {
        out.pop();
    }
    out
}

#[derive(Default)]
pub(crate) struct Skips {
    pub total: usize,
    denied: usize,
}

impl Skips {
    fn record(&mut self, error: io::Error) {
        self.total += 1;
        self.denied += usize::from(error.kind() == io::ErrorKind::PermissionDenied);
    }
}

pub(crate) fn walk(
    start: &Path,
    exclusions: &Exclusions,
    other_roots: &[Root],
    canceled: impl Fn() -> bool,
    mut publish: impl FnMut(Vec<(PathBuf, bool)>),
) -> Skips {
    let mut skipped = Skips::default();
    let mut directories = vec![start.to_owned()];
    let mut batch = Vec::with_capacity(BATCH);
    while let Some(directory) = directories.pop() {
        if canceled() {
            break;
        }
        let items = match fs::read_dir(&directory) {
            Ok(items) => items,
            Err(error) => {
                skipped.record(error);
                continue;
            }
        };
        for item in items {
            let item = match item {
                Ok(value) => value,
                Err(error) => {
                    skipped.record(error);
                    continue;
                }
            };
            let path = item.path();
            if exclusions.contains(&path) {
                continue;
            }
            // On Windows, DirEntry::metadata() reads cached WIN32_FIND_DATAW attributes
            // with zero extra syscall and exposes ALL reparse points (cloud, ProjFS, WCI).
            let metadata = match item.metadata() {
                Ok(value) => value,
                Err(error) => {
                    skipped.record(error);
                    continue;
                }
            };
            let attrs = metadata.file_attributes();
            let is_directory = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
            if is_directory
                && traversable(&path, attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0)
                && !other_roots.iter().any(|root| root.path == path)
            {
                directories.push(path.clone());
            }
            batch.push((path, is_directory));
            if batch.len() >= BATCH {
                if canceled() {
                    return skipped;
                }
                publish(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)));
            }
        }
    }
    if !batch.is_empty() && !canceled() {
        publish(batch);
    }
    skipped
}

fn traversable(path: &Path, is_reparse: bool) -> bool {
    if !is_reparse {
        return true;
    }
    // SAFETY: The path is terminated and FILE_ATTRIBUTE_TAG_INFO matches FileAttributeTagInfo.
    // OPEN_REPARSE_POINT inspects the entry itself, and the handle is always closed.
    unsafe {
        let handle = CreateFileW(
            wide(path).as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        let read = GetFileInformationByHandleEx(
            handle,
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        );
        CloseHandle(handle);
        read != 0 && info.ReparseTag & 0x2000_0000 == 0
    }
}

const SAVE_INTERVAL: Duration = Duration::from_secs(900);

enum Command {
    Mounts,
    Rebuild,
    Exclusions(Vec<PathBuf>),
    WatchEvent,
    Stop,
}

pub(crate) struct Indexer {
    commands: mpsc::Sender<Command>,
    epoch: Arc<AtomicU64>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Indexer {
    pub fn start(catalog: Arc<Catalog>, data_dir: PathBuf, paths: Vec<PathBuf>) -> Self {
        let (commands, receiver) = mpsc::channel();
        let wake_tx = commands.clone();
        let epoch = Arc::new(AtomicU64::new(0));
        let worker_epoch = Arc::clone(&epoch);
        let worker = thread::spawn(move || {
            Service::new(catalog, data_dir, paths, worker_epoch, wake_tx).run(receiver)
        });
        Self {
            commands,
            epoch,
            worker: Some(worker),
        }
    }

    fn send(&self, command: Command) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.commands.send(command);
    }

    pub fn mounts(&self) {
        self.send(Command::Mounts);
    }
    pub fn rebuild(&self) {
        self.send(Command::Rebuild);
    }
    pub fn exclusions(&self, paths: Vec<PathBuf>) {
        self.send(Command::Exclusions(paths));
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        self.send(Command::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Service {
    catalog: Arc<Catalog>,
    data_dir: PathBuf,
    roots: Vec<Root>,
    exclusions: Exclusions,
    epoch: Arc<AtomicU64>,
    scan: u64,
    events: mpsc::Receiver<Change>,
    watch_output: mpsc::SyncSender<Change>,
    wake_tx: mpsc::Sender<Command>,
    watch_notified: Arc<AtomicBool>,
    watched: Vec<(Root, DriveWatch)>,
    overflow: Arc<AtomicBool>,
}

impl Service {
    fn new(
        catalog: Arc<Catalog>,
        data_dir: PathBuf,
        paths: Vec<PathBuf>,
        epoch: Arc<AtomicU64>,
        wake_tx: mpsc::Sender<Command>,
    ) -> Self {
        let (watch_output, events) = mpsc::sync_channel(4096);
        let overflow = Arc::new(AtomicBool::new(false));
        let exclusions = Exclusions::new(paths.into_iter().chain([data_dir.clone()]));
        Self {
            catalog,
            data_dir,
            roots: Vec::new(),
            exclusions,
            epoch,
            scan: 0,
            events,
            watch_output,
            wake_tx,
            watch_notified: Arc::new(AtomicBool::new(false)),
            watched: Vec::new(),
            overflow,
        }
    }

    fn run(mut self, commands: mpsc::Receiver<Command>) {
        self.catalog.change(|data| data.state.indexing = true);
        self.roots = self.discover();
        self.register_watches();
        self.load_cache();
        let mut rescan = true;
        let mut more_events = false;
        let mut next_mounts = Instant::now() + Duration::from_secs(60);
        let mut next_maintenance = Instant::now() + Duration::from_secs(300);
        let mut next_review = Instant::now() + Duration::from_secs(1800);
        let mut next_save = Instant::now() + SAVE_INTERVAL;
        let mut dirty = false;
        let mut stopping = false;
        loop {
            let mut refresh = false;
            let first = if rescan || more_events {
                commands.try_recv().ok()
            } else {
                let mut deadline = next_mounts.min(next_maintenance).min(next_review);
                if dirty {
                    deadline = deadline.min(next_save);
                }
                let timeout = deadline.saturating_duration_since(Instant::now());
                match commands.recv_timeout(timeout) {
                    Ok(command) => Some(command),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            };
            for command in first.into_iter().chain(commands.try_iter()) {
                match command {
                    Command::Mounts => refresh = true,
                    Command::Rebuild => rescan = true,
                    Command::Exclusions(paths) => {
                        self.exclusions =
                            Exclusions::new(paths.into_iter().chain([self.data_dir.clone()]));
                        let exclusions = &self.exclusions;
                        self.catalog.change(|data| {
                            data.normal.retain_paths(|path| !exclusions.contains(path))
                        });
                        refresh = true;
                        rescan = true;
                    }
                    Command::WatchEvent => {}
                    Command::Stop => stopping = true,
                }
            }
            if stopping {
                break;
            }
            let now = Instant::now();
            if refresh || now >= next_mounts {
                next_mounts = now + Duration::from_secs(60);
                let roots = self.discover();
                if roots != self.roots {
                    self.refresh_mounts(roots);
                    rescan = true;
                }
                self.register_watches();
            }
            if now >= next_maintenance {
                next_maintenance = now + Duration::from_secs(300);
                rescan |= self.roots.len() != self.watched.len();
            }
            if now >= next_review {
                next_review = now + Duration::from_secs(1800);
                rescan = true;
            }
            if rescan {
                let completed = self.scan_roots();
                rescan = !completed;
                more_events = false;
                if completed {
                    self.save_cache();
                    dirty = false;
                    next_save = Instant::now() + SAVE_INTERVAL;
                }
            }
            if !rescan {
                let (changed, lost, more) = self.apply_events();
                if changed && !dirty {
                    next_save = Instant::now() + SAVE_INTERVAL;
                }
                dirty |= changed;
                rescan = lost;
                more_events = more;
            }
            if dirty && now >= next_save && !rescan {
                self.save_cache();
                dirty = false;
                next_save = Instant::now() + SAVE_INTERVAL;
            }
        }
        self.watched.clear();
        if dirty && !rescan {
            self.save_cache();
        }
    }

    fn discover(&self) -> Vec<Root> {
        win::local_roots()
            .into_iter()
            .filter(|root| !self.exclusions.contains(&root.path))
            .collect()
    }

    fn refresh_mounts(&mut self, roots: Vec<Root>) {
        let previous = &self.roots;
        self.catalog.change(|data| {
            data.normal.retain_paths(|path| {
                root_for(path, &roots).is_some_and(|now| root_for(path, previous) == Some(now))
            });
            data.admin.retain_paths(|path| {
                root_for(path, &roots).is_some_and(|now| root_for(path, previous) == Some(now))
            });
        });
        self.roots = roots;
        self.register_watches();
    }

    fn register_watches(&mut self) {
        self.watched
            .retain(|(root, watcher)| watcher.active() && self.roots.contains(root));
        for root in &self.roots {
            if !self.watched.iter().any(|(watched, _)| watched == root) {
                let notified = Arc::clone(&self.watch_notified);
                let wake_tx = self.wake_tx.clone();
                if let Ok(watcher) = DriveWatch::start(
                    root.clone(),
                    self.watch_output.clone(),
                    Arc::clone(&self.overflow),
                    move || {
                        if !notified.swap(true, Ordering::AcqRel) {
                            let _ = wake_tx.send(Command::WatchEvent);
                        }
                    },
                ) {
                    self.watched.push((root.clone(), watcher));
                }
            }
        }
    }

    fn scan_roots(&mut self) -> bool {
        self.scan += 1;
        let scan = self.scan;
        let epoch = self.epoch.load(Ordering::Acquire);
        let canceled = || self.epoch.load(Ordering::Acquire) != epoch;
        let mut skipped = Skips::default();
        self.catalog.change(|data| {
            data.state.indexing = true;
            data.state.skipped = 0;
            data.state.denied = 0;
        });
        for root in &self.roots {
            let stats = walk(
                &root.path,
                &self.exclusions,
                &self.roots,
                canceled,
                |batch| {
                    self.catalog
                        .change(|data| insert(&mut data.normal, batch, scan));
                },
            );
            skipped.total += stats.total;
            skipped.denied += stats.denied;
            if canceled() {
                return false;
            }
        }
        self.catalog.change(|data| {
            data.normal
                .retain(|_, record| record.state >> 4 == (scan as u32 & 0x0fff_ffff));
            data.state.indexing = false;
            data.state.skipped = skipped.total;
            data.state.denied = skipped.denied;
        });
        true
    }

    fn apply_events(&mut self) -> (bool, bool, bool) {
        self.watch_notified.store(false, Ordering::Release);
        let lost = self.overflow.swap(false, Ordering::AcqRel);
        let mut paths = BTreeMap::new();
        let mut seen = 0usize;
        for event in self.events.try_iter().take(4096) {
            seen += 1;
            if !self.exclusions.contains(&event.path)
                && root_for(&event.path, &self.roots) == Some(event.root.as_ref())
                && event.path != event.root.path
            {
                // Preserve notification order across case-only renames. A replacement
                // at the same key must invalidate descendants before walking it again.
                let key = PathKey::new(&event.path);
                let state = paths
                    .entry(key)
                    .or_insert_with(|| (PathBuf::new(), false, false));
                *state = (event.path, event.remove, state.2 || event.remove);
            }
        }
        let changed = !paths.is_empty();
        let epoch = self.epoch.load(Ordering::Acquire);
        for (key, (path, remove, replaced)) in paths {
            if self.epoch.load(Ordering::Acquire) != epoch {
                return (changed, true, false);
            }
            if replaced {
                self.catalog.change(|data| {
                    data.normal.remove_subtree(&key);
                    data.admin.remove_subtree(&key);
                });
            }
            if remove {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).ok();
            match metadata {
                Some(metadata) => {
                    let directory = metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
                    let exists = self
                        .catalog
                        .0
                        .read()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .normal
                        .get(&key)
                        .is_some();
                    self.catalog.change(|data| {
                        insert(&mut data.normal, [(path.clone(), directory)], self.scan)
                    });
                    if !exists
                        && directory
                        && traversable(
                            &path,
                            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0,
                        )
                    {
                        walk(
                            &path,
                            &self.exclusions,
                            &self.roots,
                            || self.epoch.load(Ordering::Acquire) != epoch,
                            |batch| {
                                self.catalog
                                    .change(|data| insert(&mut data.normal, batch, self.scan));
                            },
                        );
                    }
                }
                None => {
                    self.catalog.change(|data| {
                        data.normal.remove_subtree(&key);
                        data.admin.remove_subtree(&key);
                    });
                }
            }
        }
        (changed, lost, seen == 4096)
    }

    fn load_cache(&self) {
        let Ok(file) = File::open(self.data_dir.join("index.bin")) else {
            return;
        };
        let mut input = BufReader::new(file);
        let result = (|| {
            let mut magic = [0; 8];
            input.read_exact(&mut magic)?;
            if &magic != FORMAT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Unknown index format",
                ));
            }
            let count = read_u32(&mut input)?;
            if count > MAX_CACHE_ENTRIES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid index entry count",
                ));
            }
            if count > 4096 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid index roots",
                ));
            }
            let mut saved = Vec::new();
            for _ in 0..count {
                saved.push(Root {
                    path: read_wide(&mut input)?.into(),
                    identity: read_wide(&mut input)?,
                });
            }
            let count = read_u32(&mut input)?;
            if count > MAX_CACHE_ENTRIES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid index entry count",
                ));
            }
            let mut batch = Vec::new();
            for _ in 0..count {
                let path = PathBuf::from(read_wide(&mut input)?);
                let mut flag = [0; 1];
                input.read_exact(&mut flag)?;
                if flag[0] > 1
                    || path
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Invalid cache record",
                    ));
                }
                if root_for(&path, &self.roots)
                    .is_some_and(|root| root_for(&path, &saved) == Some(root))
                    && !self.exclusions.contains(&path)
                {
                    batch.push((path, flag[0] != 0));
                    if batch.len() >= BATCH {
                        self.catalog
                            .change(|data| insert(&mut data.normal, batch.drain(..), 0));
                    }
                }
            }
            self.catalog
                .change(|data| insert(&mut data.normal, batch, 0));
            Ok(())
        })();
        if result.is_err() {
            self.catalog.change(|data| data.normal = Records::default());
        }
    }

    fn save_cache(&self) {
        // Only this service mutates normal records. Serialize a bounded batch
        // under a read lock and release it before disk I/O or sync_all.
        let result = write_atomic(&self.data_dir.join("index.bin"), |output| {
            output.write_all(FORMAT)?;
            output.write_all(&(self.roots.len() as u32).to_le_bytes())?;
            for root in &self.roots {
                write_wide(output, root.path.as_os_str())?;
                write_wide(output, &root.identity)?;
            }
            let count = self
                .catalog
                .0
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .normal
                .len();
            output.write_all(&(count as u32).to_le_bytes())?;
            const CHUNK: usize = 256 * 1024;
            let mut buffer = Vec::with_capacity(CHUNK);
            let mut path = PathBuf::new();
            let (mut i, mut j) = (0, 0);
            loop {
                buffer.clear();
                let data = self.catalog.0.read().unwrap_or_else(|e| e.into_inner());
                while let Some(folder) = data.normal.folders.get(i) {
                    let row = folder.rows[j];
                    folder.build(row, &mut path);
                    write_wide(&mut buffer, path.as_os_str())?;
                    buffer.push(u8::from(row.directory()));
                    j += 1;
                    if j == folder.rows.len() {
                        i += 1;
                        j = 0;
                    }
                    if buffer.len() >= CHUNK {
                        break;
                    }
                }
                drop(data);
                if buffer.is_empty() {
                    break;
                }
                output.write_all(&buffer)?;
            }
            Ok(())
        });
        self.catalog.change(|data| {
            data.state.warning = result
                .err()
                .map(|error| format!("Index could not be saved: {error}"));
        });
    }
}

pub(crate) fn root_for<'a>(path: &Path, roots: &'a [Root]) -> Option<&'a Root> {
    roots
        .iter()
        .filter(|root| path.starts_with(&root.path))
        .max_by_key(|root| root.path.as_os_str().len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusions_match_case_and_component_boundaries() {
        let exclusions = Exclusions::new([r"c:\PRIVATE".into(), r"F:\".into()]);
        assert!(exclusions.contains(Path::new(r"C:\private\file.txt")));
        assert!(!exclusions.contains(Path::new(r"C:\privately\file.txt")));
        assert!(exclusions.contains(Path::new(r"F:\file.txt")));
        assert!(!exclusions.contains(Path::new(r"C:\f\file.txt")));
    }

    #[test]
    fn exclusions_fold_unicode_paths_and_pathkey_dedups_case() {
        let exclusions = Exclusions::new([r"C:\Übersicht".into()]);
        assert!(exclusions.contains(Path::new(r"c:\übersicht\doc.txt")));
        assert!(!exclusions.contains(Path::new(r"c:\übersichtlich\doc.txt")));
        assert_eq!(
            PathKey::new(Path::new(r"C:\Docs\Report.PDF")),
            PathKey::new(Path::new(r"c:/docs/report.pdf"))
        );
        let mut records = Records::default();
        insert(
            &mut records,
            [
                (r"C:\DOCS\sub\a.txt".into(), false),
                (r"C:\DOCUMENTS\a.txt".into(), false),
            ],
            1,
        );
        records.remove_subtree(&PathKey::new(Path::new(r"C:\Docs")));
        assert_eq!(records.len(), 1);
        assert!(
            records
                .get(&PathKey::new(Path::new(r"C:\DOCUMENTS\a.txt")))
                .is_some()
        );
    }

    #[test]
    fn dense_slots_survive_replace_remove_and_retain() {
        let catalog = Catalog::default();
        catalog.change(|data| {
            insert(
                &mut data.normal,
                [
                    (r"C:\docs".into(), true),
                    (r"C:\docs.old".into(), true),
                    (r"C:\docs\nested\note".into(), false),
                    (r"C:\keep".into(), false),
                    (r"C:\remove".into(), true),
                    (r"C:\KEEP".into(), true),
                ],
                1,
            );
            data.normal
                .remove_subtree(&PathKey::new(Path::new(r"C:\docs")));
            data.normal.retain_paths(|path| !path.ends_with("remove"));
            assert_eq!(data.normal.len(), 2);
            assert_eq!(data.normal.slots.len(), 1);
        });
        assert_eq!(
            catalog.search("docs", || false)[0].path,
            Path::new(r"C:\docs.old")
        );
        let rows = catalog.search("keep", || false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].directory);
        assert!(catalog.search("note", || false).is_empty());
        assert!(catalog.search("keep", || true).is_empty());
    }

    #[test]
    fn bounded_ranking_preserves_late_exact_hits_and_path_ties() {
        let catalog = Catalog::default();
        catalog.change(|data| {
            insert(
                &mut data.normal,
                (0..300)
                    .rev()
                    .map(|i| (format!(r"C:\docs\Übung-{i:03}").into(), false)),
                0,
            );
            insert(&mut data.normal, [(r"C:\zzz\Übung".into(), true)], 0);
        });
        let rows = catalog.search("übung", || false);
        assert_eq!(rows.len(), MAX_RESULTS);
        assert_eq!(rows[0].path, Path::new(r"C:\zzz\Übung"));
        assert_eq!(rows[99].path, Path::new(r"C:\docs\Übung-098"));
    }

    #[test]
    fn sibling_cache_preserves_name_priority_and_admin_deduplication() {
        let catalog = Catalog::default();
        let session = AtomicBool::new(true);
        catalog.add_admin(
            &session,
            vec![
                (r"C:\Taxes\invoice.pdf".into(), false),
                (r"C:\Taxes\private.pdf".into(), false),
            ],
        );
        catalog.change(|data| {
            insert(
                &mut data.normal,
                [
                    (r"C:\Taxes\a.pdf".into(), false),
                    (r"C:\Taxes\invoice.pdf".into(), false),
                    (r"C:\Other\invoice.pdf".into(), false),
                ],
                0,
            )
        });
        assert_eq!(catalog.search("taxse inovice", || false).len(), 1);
        assert_eq!(catalog.search("taxes", || false).len(), 3);
        catalog.clear_admin();
        assert_eq!(catalog.search("taxes", || false).len(), 2);
    }

    #[test]
    #[ignore = "requires FIND_FILES_BENCH_DIR with an existing index.bin"]
    fn bench_search() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let catalog = Arc::new(Catalog::default());
        let (wake_tx, _) = mpsc::channel();
        let mut service = Service::new(
            Arc::clone(&catalog),
            std::env::var_os("FIND_FILES_BENCH_DIR").unwrap().into(),
            vec![],
            Arc::new(AtomicU64::new(0)),
            wake_tx,
        );
        service.roots = service.discover();
        let start = Instant::now();
        service.load_cache();
        let count = catalog.status().unwrap().count;
        assert!(count > 0);
        println!("{count} entries loaded in {:?}", start.elapsed());
        std::thread::sleep(Duration::from_millis(150));
        for text in [
            "u",
            "uo",
            "uos",
            "doc",
            "report",
            "invoice",
            "inovice",
            "tax inovice",
            "windows",
            "zzqxvjk",
        ] {
            for changed in [false, true] {
                let mut times = Vec::new();
                let mut digest = None;
                for i in 0..6 {
                    if changed {
                        catalog.change(|data| {
                            insert(
                                &mut data.normal,
                                [(format!(r"C:\bench\item{i}.tmp").into(), false)],
                                0,
                            )
                        });
                    }
                    let start = Instant::now();
                    let rows = catalog.search(text, || std::hint::black_box(false));
                    if i > 0 {
                        times.push(start.elapsed());
                    }
                    let mut hash = DefaultHasher::new();
                    for row in rows {
                        row.path.hash(&mut hash);
                        row.directory.hash(&mut hash);
                    }
                    assert_eq!(*digest.get_or_insert(hash.finish()), hash.finish());
                }
                times.sort();
                println!(
                    "{text:12} changed={changed:<5} {:9.3} ms {:016x}",
                    times[2].as_secs_f64() * 1000.,
                    digest.unwrap()
                );
            }
        }

        for text in [
            "a",
            "e",
            "pdf",
            ".git",
            "git main",
            "CMakeFiles",
            "system volume",
            "recycle",
            "appdata",
            "résumé",
            "文",
            r"users\",
            "src main",
            "exe",
            "documents",
            "png",
            "rust",
            "invoice.pdf",
            "file",
            "txt",
            "download",
            "config",
            "index",
            "2025",
            "win",
            "ctrl",
            "uOs",
            "microsoft",
            "test",
            "lib",
            "readme",
            "bin",
            "space",
            "lecture",
            "2026",
            "dll",
            "word",
            "desktop",
            "data",
            "temp",
        ] {
            let mut hash = DefaultHasher::new();
            for row in catalog.search(text, || false) {
                row.path.as_os_str().hash(&mut hash);
                row.directory.hash(&mut hash);
            }
            println!("check {text} {:016x}", hash.finish());
        }
        println!("search complete");
        std::thread::sleep(Duration::from_millis(200));
        if let Some(out) = std::env::var_os("FIND_FILES_BENCH_SAVE") {
            service.data_dir = PathBuf::from(out);
            assert!(!service.data_dir.join("index.bin").exists());
            let start = Instant::now();
            service.save_cache();
            assert!(catalog.status().unwrap().warning.is_none());
            println!("save {:?}", start.elapsed());
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn watcher_fixture(name: &str) -> (Service, Arc<Root>) {
        let path = std::env::temp_dir().join(format!("ff-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        let root = Arc::new(Root {
            path: path.clone(),
            identity: "fixture".into(),
        });
        let (wake_tx, _) = mpsc::channel();
        let mut service = Service::new(
            Arc::default(),
            path.join("data"),
            vec![],
            Arc::default(),
            wake_tx,
        );
        service.roots.push((*root).clone());
        (service, root)
    }

    #[test]
    fn case_only_rename_keeps_new_spelling() {
        let (mut service, root) = watcher_fixture("case");
        let new = root.path.join("Budget.txt");
        fs::write(&new, b"").unwrap();
        for (path, remove) in [(root.path.join("budget.txt"), true), (new.clone(), false)] {
            service
                .watch_output
                .send(Change {
                    root: root.clone(),
                    path,
                    remove,
                })
                .unwrap();
        }
        service.apply_events();
        let rows = service.catalog.search("budget", || false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, new);
    }

    #[test]
    fn directory_replacement_drops_old_children_and_finds_new_ones() {
        let (mut service, root) = watcher_fixture("replace");
        let dir = root.path.join("docs");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("fresh.txt"), b"").unwrap();
        service.catalog.change(|data| {
            insert(
                &mut data.normal,
                [(dir.clone(), true), (dir.join("stale.txt"), false)],
                0,
            )
        });
        for remove in [true, false] {
            service
                .watch_output
                .send(Change {
                    root: root.clone(),
                    path: dir.clone(),
                    remove,
                })
                .unwrap();
        }
        service.apply_events();
        assert!(service.catalog.search("stale.txt", || false).is_empty());
        assert_eq!(service.catalog.search("fresh.txt", || false).len(), 1);
    }

    #[test]
    fn pages_cover_identical_names_and_lower_ranked_matches_once() {
        let catalog = Catalog::default();
        let paths: Vec<PathBuf> = (0..740)
            .map(|i| PathBuf::from(format!(r"C:\{i:04}\item.txt")))
            .collect();
        catalog.change(|data| {
            insert(
                &mut data.normal,
                paths.iter().rev().map(|p| (p.clone(), false)),
                0,
            );
            insert(
                &mut data.admin,
                [
                    (paths[0].clone(), false),
                    (r"C:\tmp\item.txt.bak".into(), false),
                ],
                0,
            );
        });
        catalog.0.write().unwrap().state.count = 300_000;
        let mut got = Vec::new();
        let mut cursor = None;
        for _ in 0..8 {
            let (rows, next) = catalog.page("item.txt", cursor.as_ref(), || false);
            got.extend(rows.into_iter().map(|r| r.path));
            cursor = next;
        }
        assert!(cursor.is_none());
        assert_eq!(got.len(), 741);
        assert_eq!(&got[..740], paths.as_slice());
        assert_eq!(got[740], Path::new(r"C:\tmp\item.txt.bak"));
    }

    #[test]
    fn full_last_page_has_no_more_results() {
        let catalog = Catalog::default();
        catalog.change(|data| {
            insert(
                &mut data.normal,
                (0..100).map(|i| (format!(r"C:\a\doc-{i}").into(), false)),
                0,
            )
        });
        let (rows, more) = catalog.page("doc", None, || false);
        assert_eq!(rows.len(), 100);
        assert!(more.is_none());
    }

    #[test]
    fn folder_filters_keep_parent_typos_and_newly_inserted_names() {
        let catalog = Catalog::default();
        catalog.change(|data| {
            insert(&mut data.normal, [(r"C:\Taxes\old.txt".into(), false)], 0);
        });
        assert!(catalog.search("tax inovice", || false).is_empty());
        catalog.change(|data| {
            insert(
                &mut data.normal,
                (0..113).map(|i| (format!(r"C:\Taxes\invoice-{i:03}.pdf").into(), false)),
                1,
            );
        });
        for query in ["tax inovice", "taxse pdf", "invöice"] {
            let (first, next) = catalog.page(query, None, || false);
            assert_eq!(first.len(), 100);
            let (rest, end) = catalog.page(query, next.as_ref(), || false);
            assert_eq!(rest.len(), 13);
            assert!(end.is_none());
            assert!(first.last().unwrap().path < rest[0].path);
        }
    }

    #[test]
    fn denied_is_a_subset_of_scan_errors() {
        let mut skips = Skips::default();
        skips.record(io::Error::from_raw_os_error(5));
        skips.record(io::Error::from_raw_os_error(2));
        assert_eq!((skips.total, skips.denied), (2, 1));
    }

    #[test]
    fn ranking_matches_exhaustive_sort_with_ties_and_cancellation() {
        let catalog = Catalog::default();
        let words = [
            "Übung", "data", "inovice", "invoice", "taxes", "test", "测试", "🐢", "file", "Résumé",
            "doc", "alpha", "index", "αβγδ", "archive",
        ];
        catalog.change(|data| {
            insert(
                &mut data.normal,
                (0..12500).rev().map(|i| {
                    let parent = words[(i / 13) % words.len()];
                    let name = words[(i * 7) % words.len()];
                    (format!(r"C:\{parent}\{name}-{i:05}.txt").into(), false)
                }),
                0,
            );
        });
        // Exercise partitioning without a huge fixture.
        catalog.0.write().unwrap().state.count = 300_000;
        for text in words.into_iter().chain([
            "inv",
            "tax inovice",
            "αβδγ",
            "🐢 doc",
            "é",
            "ü",
            "txt",
            "xx",
            "testing",
            "test 01",
        ]) {
            let query = Query::new(text);
            let mut expected: Vec<_> = catalog
                .0
                .read()
                .unwrap()
                .normal
                .folders
                .iter()
                .flat_map(|f| f.rows.iter().map(move |&r| (f, r)))
                .filter_map(|(f, r)| {
                    query.score(&f.entry(r)).map(|score| {
                        let mut path = PathBuf::new();
                        f.build(r, &mut path);
                        (score, path)
                    })
                })
                .collect();
            expected.sort();
            let expected: Vec<_> = expected
                .into_iter()
                .take(MAX_RESULTS)
                .map(|(_, path)| path)
                .collect();
            let actual: Vec<_> = catalog
                .search(text, || false)
                .into_iter()
                .map(|row| row.path)
                .collect();
            assert_eq!(actual, expected, "{text}");
        }
        let checks = AtomicU64::new(0);
        assert!(
            catalog
                .search("txt", || checks.fetch_add(1, Ordering::Relaxed) > 4)
                .is_empty()
        );
    }

    #[test]
    fn cache_respects_admin_exclusions_volume_identity_and_truncation() {
        let (mut service, root) = watcher_fixture("cache");
        fs::create_dir_all(&service.data_dir).unwrap();
        let file = service.data_dir.join("index.bin");
        service.catalog.change(|data| {
            insert(
                &mut data.normal,
                (0..1030).map(|i| (root.path.join(format!("public{i}")), false)),
                0,
            );
            insert(&mut data.admin, [(root.path.join("admin-only"), false)], 0);
        });
        service.save_cache();
        let bytes = fs::read(&file).unwrap();
        assert!(
            !bytes
                .windows(20)
                .any(|w| w == b"a\0d\0m\0i\0n\0-\0o\0n\0l\0y\0")
        );
        service.catalog = Arc::default();
        service.exclusions = Exclusions::new([root.path.join("public0")]);
        service.load_cache();
        assert_eq!(service.catalog.status().unwrap().count, 1029);
        service.catalog = Arc::default();
        service.roots[0].identity = "replacement".into();
        service.load_cache();
        assert_eq!(service.catalog.status().unwrap().count, 0);
        service.roots[0] = (*root).clone();
        fs::write(&file, &bytes[..bytes.len() - 1]).unwrap();
        service.load_cache();
        assert_eq!(service.catalog.status().unwrap().count, 0);
    }

    #[test]
    fn packed_pool_keeps_extended_names_raw_utf16_and_alternate_casing() {
        use std::os::windows::ffi::OsStringExt;
        let raw = Path::new(r"C:\MiXeD").join(std::ffi::OsString::from_wide(&[0xd800, 65, 66, 67]));
        let long = Path::new(r"C:\MiXeD").join("水".repeat(200));
        let alt = PathBuf::from(r"c:\mixed\Other.TXT");
        let mut map = Records::default();
        insert(
            &mut map,
            [
                (raw.clone(), false),
                (long.clone(), false),
                (alt.clone(), true),
            ],
            42,
        );
        for i in 0..256 {
            let name = if i % 2 == 0 { "Temporary" } else { "teMPORAry" };
            insert(&mut map, [(Path::new(r"C:\MiXeD").join(name), false)], 43);
        }
        map.retain(|_, row| row.state >> 4 == 42);
        assert_eq!(map.count, 3);
        let folder = &map.folders[0];
        for path in [raw, long, alt] {
            let row = map.get(&PathKey::new(&path)).unwrap();
            let mut actual = PathBuf::new();
            folder.build(row, &mut actual);
            assert_eq!(actual.as_os_str(), path.as_os_str());
        }
    }

    #[test]
    fn subtree_removals_keep_folder_masks_and_slots_aligned() {
        let catalog = Catalog::default();
        catalog.change(|data| {
            insert(
                &mut data.normal,
                (0..1000).map(|i| (format!(r"C:\f{i}\Exact-{i}").into(), false)),
                1,
            );
            for i in (0..1000).step_by(2) {
                data.normal
                    .remove_subtree(&PathKey::new(Path::new(&format!(r"C:\f{i}"))));
            }
            assert_eq!(data.normal.len(), 500);
            assert_eq!(data.normal.filters.len(), 500);
            for (i, f) in data.normal.folders.iter().enumerate() {
                assert_eq!(data.normal.slots[&f.key], i);
            }
        });
        assert_eq!(catalog.search("Exact-", || false).len(), 100);
    }

    #[test]
    fn remove_subtree_shrinks_excess_capacity() {
        let mut records = Records::default();
        insert(
            &mut records,
            (0..2000).map(|i| (format!(r"C:\churn\f{i}\item.txt").into(), false)),
            1,
        );
        let peak_cap = records.folders.capacity();
        assert!(peak_cap >= 2000);
        records.remove_subtree(&PathKey::new(Path::new(r"C:\churn")));
        assert_eq!(records.len(), 0);
        assert!(records.folders.capacity() < peak_cap / 2);
        assert!(records.filters.capacity() < peak_cap / 2);
    }

    #[test]
    fn save_interval_is_debounced_and_indexer_stops_cleanly() {
        struct Guard(PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        assert_eq!(SAVE_INTERVAL, Duration::from_secs(900));

        // Verify dirty events stay in memory until save_cache(), which writes cleanly with no .new leftovers.
        let (mut service, root) = watcher_fixture("debounce-stop");
        let _guard = Guard(root.path.clone());
        fs::create_dir_all(&service.data_dir).unwrap();
        let file = root.path.join("queued.txt");
        fs::write(&file, b"ok").unwrap();
        service
            .watch_output
            .send(Change {
                root: Arc::clone(&root),
                path: file,
                remove: false,
            })
            .unwrap();
        let (changed, lost, _) = service.apply_events();
        assert!(changed && !lost);
        assert!(!service.data_dir.join("index.bin").exists());
        service.save_cache();
        assert!(service.catalog.status().unwrap().warning.is_none());
        assert!(service.data_dir.join("index.bin").exists());
        let leftovers = fs::read_dir(&service.data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "new"))
            .count();
        assert_eq!(leftovers, 0);

        // Verify Indexer::drop stops the worker cleanly without scanning host drives.
        let stop_dir = std::env::temp_dir().join(format!("ff-stop-clean-{}", std::process::id()));
        fs::create_dir_all(&stop_dir).unwrap();
        let _stop_guard = Guard(stop_dir.clone());
        let all_drives: Vec<PathBuf> = ('A'..='Z').map(|c| format!("{c}:\\").into()).collect();
        let indexer = Indexer::start(Arc::default(), stop_dir, all_drives);
        drop(indexer);
    }
}
