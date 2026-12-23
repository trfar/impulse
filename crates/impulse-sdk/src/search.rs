//! Fuzzy search over the loaded library, backed by nucleo's matcher.
//!
//! The index is rebuilt whenever the browse session loads new data. Entries
//! are albums, artists, and tracks; each carries a normalized haystack that
//! the fuzzy matcher scores against the normalized query.

use impulse_core::{Album, Artist, ItemId, Track};
use nucleo::{Matcher, Utf32Str};

pub use impulse_core::{HitKind, SearchHit};

/// Normalize a title/query for matching: lowercase, fold common leet
/// substitutions (`4`→`a`, `$`→`s`, …), and drop everything that isn't
/// alphanumeric. Both sides go through this, so `badass` and `BADASS` match
/// `B4DA$$`, and `don't` matches `dont`. Display text is never normalized —
/// only the haystack/needle used for scoring.
pub fn normalize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '0' => out.push('o'),
            '1' => out.push('i'),
            '3' => out.push('e'),
            '4' => out.push('a'),
            '5' => out.push('s'),
            '7' => out.push('t'),
            '$' => out.push('s'),
            '@' => out.push('a'),
            '+' => out.push('t'),
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_lowercase()),
            c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out
}

#[derive(Debug)]
struct Entry {
    kind: HitKind,
    id: ItemId,
    title: String,
    subtitle: String,
    haystack: String,
}

#[derive(Debug, Default)]
pub struct SearchIndex {
    entries: Vec<Entry>,
    matcher: Matcher,
}

impl SearchIndex {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            matcher: Matcher::default(),
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn add_album(&mut self, album: &Album) {
        let subtitle = album.artist.clone();
        let haystack = normalize(&format!("{} {}", album.title, album.artist));
        self.entries.push(Entry {
            kind: HitKind::Album,
            id: album.id.clone(),
            title: album.title.clone(),
            subtitle,
            haystack,
        });
    }

    pub fn add_artist(&mut self, artist: &Artist) {
        let subtitle = match artist.album_count {
            Some(n) => format!("{n} album{}", if n == 1 { "" } else { "s" }),
            None => String::new(),
        };
        let haystack = normalize(&artist.name);
        self.entries.push(Entry {
            kind: HitKind::Artist,
            id: artist.id.clone(),
            title: artist.name.clone(),
            subtitle,
            haystack,
        });
    }

    pub fn add_track(&mut self, track: &Track) {
        let subtitle = format!("{} — {}", track.artist, track.album);
        let haystack = normalize(&format!("{} {} {}", track.title, track.artist, track.album));
        self.entries.push(Entry {
            kind: HitKind::Track,
            id: track.id.clone(),
            title: track.title.clone(),
            subtitle,
            haystack,
        });
    }

    /// Fuzzy-search the index. Empty query returns no results (the UI shows
    /// the full browse view instead). Results are sorted by score, best first.
    pub fn search(&mut self, query: &str, limit: usize) -> Vec<SearchHit> {
        let needle_str = normalize(query);
        if needle_str.is_empty() || self.entries.is_empty() {
            return Vec::new();
        }
        let mut needle_buf: Vec<char> = Vec::new();
        let needle = Utf32Str::new(&needle_str, &mut needle_buf);

        let mut hits: Vec<SearchHit> = Vec::new();
        for entry in &self.entries {
            let mut hay_buf: Vec<char> = Vec::new();
            let hay = Utf32Str::new(&entry.haystack, &mut hay_buf);
            if let Some(score) = self.matcher.fuzzy_match(hay, needle) {
                hits.push(SearchHit {
                    kind: entry.kind,
                    id: entry.id.clone(),
                    title: entry.title.clone(),
                    subtitle: entry.subtitle.clone(),
                    score,
                });
            }
        }
        hits.sort_by_key(|a| std::cmp::Reverse(a.score));
        hits.truncate(limit);
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impulse_core::SourceId;

    fn sample_album() -> Album {
        Album {
            id: ItemId::new("a1"),
            source: SourceId::jellyfin("s1"),
            title: "Dark Side of the Moon".into(),
            artist: "Pink Floyd".into(),
            artist_id: None,
            artist_ids: Vec::new(),
            year: Some(1973),
            genre: None,
            track_count: None,
            duration: None,
            image_url: None,
        }
    }

    #[test]
    fn empty_query_yields_nothing() {
        let mut index = SearchIndex::new();
        index.add_album(&sample_album());
        assert!(index.search("", 10).is_empty());
        assert!(index.search("   ", 10).is_empty());
    }

    #[test]
    fn fuzzy_finds_album_by_partial_title() {
        let mut index = SearchIndex::new();
        index.add_album(&sample_album());
        let hits = index.search("dark side", 10);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].kind, HitKind::Album);
        assert_eq!(hits[0].id, ItemId::new("a1"));
    }

    #[test]
    fn normalize_folds_leet_case_and_punctuation() {
        assert_eq!(normalize("B4DA$$"), "badass");
        assert_eq!(normalize("BADASS"), "badass");
        assert_eq!(normalize("Joey BADA$$"), "joeybadass");
        assert_eq!(normalize("Don't Stop!"), "dontstop");
        assert_eq!(normalize("   "), "");
    }

    #[test]
    fn fuzzy_finds_leet_album_by_plain_query() {
        let mut index = SearchIndex::new();
        let mut album = sample_album();
        album.title = "B4DA$$".into();
        album.artist = "Joey BADA$$".into();
        index.add_album(&album);
        assert_eq!(index.search("badass", 10)[0].kind, HitKind::Album);
        assert_eq!(index.search("BADASS", 10)[0].id, ItemId::new("a1"));
        assert_eq!(index.search("joey badass", 10)[0].id, ItemId::new("a1"));
    }

    #[test]
    fn results_sorted_by_score_and_limited() {
        let mut index = SearchIndex::new();
        for i in 0..5 {
            let mut album = sample_album();
            album.id = ItemId::new(format!("a{i}"));
            album.title = format!("Dark Side {i}");
            index.add_album(&album);
        }
        let hits = index.search("dark", 2);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].score >= hits[1].score);
    }
}
