use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};

pub(crate) const DIRECTORY: u32 = 1;
const GENERATED: u32 = 2;
const SYSTEM: u32 = 4;
const GIT: u32 = 8;

pub(crate) fn flags(parent: &str, name: &str, directory: bool) -> u32 {
    let mut flags = if directory { DIRECTORY } else { 0 };
    let mut follows_cmake_files = false;
    for segment in parent.split('\\').chain([name]) {
        if follows_cmake_files && segment.ends_with(".dir") {
            flags |= GENERATED;
        }
        follows_cmake_files = segment == "cmakefiles";
        if segment == "$recycle.bin" || segment == "system volume information" {
            flags |= SYSTEM;
        } else if segment == ".git" {
            flags |= GIT;
        }
    }
    flags
}

pub(crate) struct Entry<'a> {
    pub name: &'a str,
    pub parent: &'a str,
    pub filter: Filter,
    pub flags: u32,
}

#[cfg(test)]
fn fixture<'a>(name: &'a str, parent: &'a str) -> Entry<'a> {
    Entry {
        name,
        parent,
        flags: flags(parent, name, false),
        filter: Filter {
            name: signature(name),
            parent: signature(parent),
            prefix: prefix(name),
        },
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Filter {
    pub name: u64,
    pub parent: u64,
    pub prefix: u32,
}

pub(crate) fn prefix(text: &str) -> u32 {
    let mut bytes = [0; 4];
    let n = text.len().min(4);
    bytes[..n].copy_from_slice(&text.as_bytes()[..n]);
    u32::from_le_bytes(bytes)
}

// A collision only admits extra candidates. Every hit still runs the scorer.
pub(crate) fn prefix_bit(prefix: u32) -> u64 {
    1 << (prefix.wrapping_mul(0x9e3779b1) >> 26)
}

pub(crate) fn pairs(text: &str) -> u64 {
    text.as_bytes().windows(2).fold(0, |bits, w| {
        bits | prefix_bit(u16::from_le_bytes([w[0], w[1]]) as u32)
    })
}

pub(crate) fn signature(text: &str) -> u64 {
    text.chars()
        .fold(0, |bits, ch| bits | (1 << (ch as u32 % 64)))
}

pub(crate) struct Query {
    text: String,
    terms: Vec<Term>,
    prefix: u32,
    prefix_mask: u32,
    prefix_bit: u64,
    required_pairs: u64,
    fuzzy_signature: u64,
    include_generated: bool,
    include_system: bool,
    include_git: bool,
}

struct Term {
    text: String,
    characters: Vec<char>,
    signature: u64,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let text = text.trim().replace('/', "\\").to_lowercase();
        let terms = text
            .split_whitespace()
            .map(|text| Term {
                text: text.to_owned(),
                characters: text.chars().collect(),
                signature: signature(text),
            })
            .collect();
        let include_generated = text
            .split(|character: char| !character.is_alphanumeric())
            .any(|component| component == "cmakefiles");
        let include_system = text.contains("recycle") || text.contains("system volume");
        let include_git = text
            .split(|character: char| !character.is_alphanumeric())
            .any(|component| component == "git");
        Self {
            prefix_bit: prefix_bit(prefix(&text)),
            fuzzy_signature: text
                .split_whitespace()
                .filter(|term| term.chars().count() >= 4)
                .map(signature)
                .max_by_key(|bits| bits.count_ones())
                .unwrap_or(0),
            required_pairs: text
                .split_whitespace()
                .filter(|term| term.chars().count() < 4)
                .fold(0, |b, t| b | pairs(t)),
            prefix: prefix(&text),
            prefix_mask: match text.len() {
                0 => 0,
                1 => 0xff,
                2 => 0xffff,
                3 => 0xffffff,
                _ => u32::MAX,
            },
            text,
            terms,
            include_generated,
            include_system,
            include_git,
        }
    }

    pub fn visible(&self, flags: u32) -> bool {
        (flags & GENERATED == 0 || self.include_generated)
            && (flags & SYSTEM == 0 || self.include_system)
            && (flags & GIT == 0 || self.include_git)
    }

    pub fn single(&self) -> bool {
        self.terms.len() == 1
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Bitmask of character bits that MUST be present in any matching entry's signature.
    /// Terms of length < 4 cannot fuzzy-match, so every bit of their signature is required.
    pub fn required_signature(&self) -> u64 {
        self.terms
            .iter()
            .filter(|term| term.characters.len() < 4)
            .fold(0u64, |acc, term| acc | term.signature)
    }

    #[inline]
    pub fn prefix_range(&self, worst: u32) -> Option<(u32, u32)> {
        if self.terms.len() == 1 && worst <= 2 {
            Some((
                self.prefix.swap_bytes(),
                (self.prefix | !self.prefix_mask).swap_bytes(),
            ))
        } else {
            None
        }
    }
    #[inline]
    pub fn prefix_candidate(&self, prefixes: u64, worst: u32) -> bool {
        if self.terms.len() == 1 && worst <= 2 {
            return prefixes & self.prefix_bit != 0;
        }
        true
    }
    #[inline]
    pub fn folder_candidate(&self, pairs: u64, letters: u64) -> bool {
        // Any one edit can lose at most one distinct character of a term.
        let missing = self.fuzzy_signature & !letters;
        self.required_pairs & !pairs == 0 && missing & missing.wrapping_sub(1) == 0
    }

    #[inline]
    pub fn candidate(&self, filter: Filter, required: u64, worst: u32) -> bool {
        // Once 100 name hits fill the heap, weaker parent/fuzzy hits cannot enter.
        // Keep ties: path order still decides which names survive.
        if self.terms.len() == 1 && worst <= 4 {
            return if worst <= 2 {
                filter.prefix & self.prefix_mask == self.prefix
            } else {
                filter.name & self.terms[0].signature == self.terms[0].signature
            };
        }
        let combined = filter.name | filter.parent;
        combined & required == required
            && self.terms.iter().all(|term| {
                let bits = term.signature;
                let allowed = u32::from(term.characters.len() >= 4);
                (bits & !filter.name).count_ones() <= allowed
                    || (bits & !filter.parent).count_ones() <= allowed
            })
    }

    #[cfg(test)]
    pub(crate) fn score(&self, entry: &Entry) -> Option<u32> {
        self.score_cached(entry, &mut None, u32::MAX)
    }

    fn score_cached(
        &self,
        entry: &Entry,
        last: &mut Option<Option<u32>>,
        worst: u32,
    ) -> Option<u32> {
        if !self.visible(entry.flags) {
            return None;
        }
        if self.text == entry.name {
            return Some(0);
        }
        if worst < 2 {
            return None;
        }
        let mut score = 1;
        for (i, term) in self.terms.iter().enumerate() {
            let missing = (term.signature & !entry.filter.name).count_ones();
            if missing == 0 && entry.name.starts_with(&term.text) {
                score += 1;
                continue;
            }
            if score + 2 > worst {
                return None;
            }
            if missing == 0 && entry.name.contains(&term.text) {
                score += 2;
                continue;
            }
            if score + 4 > worst {
                return None;
            }
            let parent = if i == 0 {
                *last.get_or_insert_with(|| {
                    term.parent_score(entry, worst >= 13 || self.terms.len() > 1)
                })
            } else {
                term.parent_score(entry, true)
            };
            score += if parent == Some(4) {
                4
            } else if missing <= 1
                && term.characters.len() >= 4
                && fuzzy(&term.characters, entry.name)
            {
                8
            } else {
                parent?
            };
        }
        Some(score)
    }
}

impl Term {
    fn parent_score(&self, entry: &Entry, allow_fuzzy: bool) -> Option<u32> {
        let missing = (self.signature & !entry.filter.parent).count_ones();
        if missing == 0 && entry.parent.contains(&self.text) {
            Some(4)
        } else if allow_fuzzy
            && missing <= 1
            && self.characters.len() >= 4
            && fuzzy(&self.characters, entry.parent)
        {
            Some(12)
        } else {
            None
        }
    }
}

fn fuzzy(query: &[char], text: &str) -> bool {
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut component = 0;
        let mut word = 0;
        for (i, &byte) in bytes.iter().enumerate() {
            if !byte.is_ascii_alphanumeric() {
                if i.abs_diff(word + query.len()) <= 1 && one_edit(query, &text[word..i]) {
                    return true;
                }
                if byte == b'\\' {
                    if component != word
                        && i.abs_diff(component + query.len()) <= 1
                        && one_edit(query, &text[component..i])
                    {
                        return true;
                    }
                    component = i + 1;
                }
                word = i + 1;
            }
        }
        return one_edit(query, &text[word..])
            || (word != component && one_edit(query, &text[component..]));
    }
    text.split('\\').any(|component| {
        one_edit(query, component)
            || component
                .split(|character: char| !character.is_alphanumeric())
                .any(|word| one_edit(query, word))
    })
}

fn one_edit(query: &[char], word: &str) -> bool {
    if word.len() + 1 < query.len() || (word.len() > query.len() + 1 && word.is_ascii()) {
        return false;
    }
    let mut candidate = word.chars();
    let mut offset = 0;
    while offset < query.len() {
        let Some(character) = candidate.next() else {
            return offset + 1 == query.len();
        };
        if character != query[offset] {
            let rest = &query[offset + 1..];
            return candidate.clone().eq(rest.iter().copied())
                || std::iter::once(character)
                    .chain(candidate.clone())
                    .eq(rest.iter().copied())
                || candidate.clone().eq(query[offset..].iter().copied())
                || rest.split_first().is_some_and(|(&next, tail)| {
                    character == next
                        && candidate.next() == Some(query[offset])
                        && candidate.eq(tail.iter().copied())
                });
        }
        offset += 1;
    }
    candidate.nth(1).is_none()
}

pub(crate) type Cursor = (u32, PathBuf);

pub(crate) struct Ranked<'a> {
    after: Option<&'a Cursor>,
    entries: BinaryHeap<(u32, PathBuf)>,
    limit: usize,
    last_parent: Option<Option<u32>>,
    scratch: PathBuf,
}

impl<'a> Ranked<'a> {
    pub fn new(limit: usize, after: Option<&'a Cursor>) -> Self {
        Self {
            after,
            entries: BinaryHeap::new(),
            limit,
            last_parent: None,
            scratch: PathBuf::new(),
        }
    }

    pub fn worst(&self) -> u32 {
        if self.entries.len() < self.limit {
            u32::MAX
        } else {
            self.entries.peek().unwrap().0
        }
    }

    // If the first term cannot match the shared parent, it must match the name.
    pub fn parent_missed(&self) -> bool {
        self.last_parent == Some(None)
    }

    pub fn begin_folder(&mut self) {
        self.last_parent = None;
    }

    // Every child sorts after its parent. If even the parent loses a tie,
    // none of its children can displace this heap's current last result at that score.
    pub fn parent_loses(&self, parent: &Path) -> bool {
        self.entries.len() == self.limit
            && self
                .entries
                .peek()
                .is_some_and(|(score, tail)| *score != 0 && parent > tail.as_path())
    }

    pub fn push(
        &mut self,
        query: &Query,
        entry: &Entry,
        cutoff: u32,
        build: impl FnOnce(&mut PathBuf),
    ) {
        let worst = self.worst().min(cutoff);
        let Some(score) = query.score_cached(entry, &mut self.last_parent, worst) else {
            return;
        };
        if score > worst || self.after.is_some_and(|a| score < a.0) {
            return;
        }
        self.scratch.clear();
        build(&mut self.scratch);
        if self
            .after
            .is_some_and(|a| score == a.0 && self.scratch <= a.1)
        {
            return;
        }
        if self.entries.len() < self.limit {
            self.entries.push((score, self.scratch.clone()));
        } else if let Some(mut tail) = self.entries.peek_mut()
            && (score < tail.0 || (score == tail.0 && self.scratch < tail.1))
        {
            tail.0 = score;
            std::mem::swap(&mut tail.1, &mut self.scratch);
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.entries.extend(other.entries);
        while self.entries.len() > self.limit {
            self.entries.pop();
        }
    }

    pub fn sorted(self) -> Vec<Cursor> {
        self.entries.into_sorted_vec()
    }

    #[cfg(test)]
    pub fn finish(self) -> Vec<PathBuf> {
        self.entries
            .into_sorted_vec()
            .into_iter()
            .map(|(_, path)| path)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmake_target_mirrors_require_explicit_scope() {
        let original = fixture("lectures", r"c:\documents");
        let mirror = fixture("lectures", r"c:\build\cmakefiles\adc.dir\mnt\c\documents");
        let ordinary = fixture("lectures", r"c:\documents\cmakefiles\examples");
        let query = Query::new("lectures");
        assert!(query.score(&original).is_some());
        assert!(query.score(&mirror).is_none());
        assert!(query.score(&ordinary).is_some());
        assert!(Query::new("CMakeFiles lectures").score(&mirror).is_some());
        assert!(
            Query::new(r"CMakeFiles\adc.dir lectures")
                .score(&mirror)
                .is_some()
        );
    }

    #[test]
    fn filters_recycle_bin_and_git_internals_unless_explicit() {
        let recycled = fixture("wrapper", r"c:\$recycle.bin\s-1-5-21-123\gradle");
        let sys_vol = fixture("tracking.log", r"c:\system volume information");
        let git_ref = fixture("main", r"c:\repo\.git\refs\heads");
        assert!(Query::new("wrapper").score(&recycled).is_none());
        assert!(Query::new("recycle wrapper").score(&recycled).is_some());
        assert!(Query::new("tracking").score(&sys_vol).is_none());
        assert!(
            Query::new("system volume tracking")
                .score(&sys_vol)
                .is_some()
        );
        assert!(Query::new("main").score(&git_ref).is_none());
        assert!(Query::new("git main").score(&git_ref).is_some());
    }

    #[test]
    fn matches_swaps_and_mixed_parent_terms() {
        let entry = fixture("invoice.pdf", r"d:\taxes");
        assert!(Query::new("tax inovice").score(&entry).is_some());
        assert!(Query::new("tax invioce").score(&entry).is_some());
        assert!(Query::new("tax invioce.pdf").score(&entry).is_some());
        assert!(Query::new("tax xxxxxxx").score(&entry).is_none());
    }

    #[test]
    fn supports_single_insert_delete_replace_and_swap() {
        let query = "invoice".chars().collect::<Vec<_>>();
        for word in [
            "inovoice", "invice", "invoise", "inovice", "invoice", "invoiced", "nvoice",
        ] {
            assert!(one_edit(&query, word), "{word}");
        }
        for word in ["inovise", "invo", "invoiceee", "nvoiec"] {
            assert!(!one_edit(&query, word), "{word}");
        }
    }

    #[test]
    fn exact_names_outrank_prefixes_and_parent_matches() {
        let mut ranked = Ranked::new(2, None);
        for path in [r"C:\report\slides.pptx", r"C:\A\reports", r"C:\B\report"] {
            let path = PathBuf::from(path);
            let parent = path.parent().unwrap().to_string_lossy().to_lowercase();
            let name = path.file_name().unwrap().to_string_lossy().to_lowercase();
            ranked.begin_folder();
            ranked.push(
                &Query::new("report"),
                &fixture(&name, &parent),
                u32::MAX,
                |p| p.push(&path),
            );
        }
        assert_eq!(
            ranked.finish(),
            [
                PathBuf::from(r"C:\B\report"),
                PathBuf::from(r"C:\A\reports")
            ]
        );
    }

    #[test]
    fn every_term_must_match_even_after_the_first_32() {
        let query = Query::new(&format!("{}missing", "a ".repeat(32)));
        let entry = fixture("a.txt", r"c:\docs");
        assert!(query.score(&entry).is_none());
    }

    #[test]
    fn one_edit_agrees_with_exhaustive_unicode_edits() {
        let alphabet = ['a', 'é', '水'];
        let mut words = vec![String::new()];
        for len in 1..=5 {
            let more: Vec<_> = words
                .iter()
                .filter(|s| s.chars().count() == len - 1)
                .flat_map(|s| alphabet.map(|ch| format!("{s}{ch}")))
                .collect();
            words.extend(more);
        }
        for word in &words {
            let chars: Vec<_> = word.chars().collect();
            let mut variants = std::collections::HashSet::from([word.clone()]);
            for i in 0..=chars.len() {
                for ch in alphabet {
                    let mut copy = chars.clone();
                    copy.insert(i, ch);
                    variants.insert(copy.into_iter().collect());
                    if i < chars.len() {
                        let mut copy = chars.clone();
                        copy[i] = ch;
                        variants.insert(copy.into_iter().collect());
                    }
                }
                if i < chars.len() {
                    let mut copy = chars.clone();
                    copy.remove(i);
                    variants.insert(copy.into_iter().collect());
                }
                if i + 1 < chars.len() {
                    let mut copy = chars.clone();
                    copy.swap(i, i + 1);
                    variants.insert(copy.into_iter().collect());
                }
            }
            for other in &words {
                assert_eq!(
                    one_edit(&chars, other),
                    variants.contains(other),
                    "{word:?} {other:?}"
                );
            }
        }
    }
}
