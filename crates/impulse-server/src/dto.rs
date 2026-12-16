//! Jellyfin wire types (serde) and mapping into core domain types.
//!
//! Jellyfin returns far more fields than we use; we deserialize only the music
//! relevant subset and ignore the rest. Field names are PascalCase per the
//! Jellyfin 12.x API.

use impulse_core::{Album, Artist, ItemId, Library, SourceId, Track};
use serde::Deserialize;
use std::time::Duration;

/// Helper to deserialize a field that could be a string or an object with a "Name" field.
fn deserialize_string_or_object<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::{self, MapAccess, Visitor};
    use std::fmt;

    struct StringOrObject;

    impl<'de> Visitor<'de> for StringOrObject {
        type Value = String;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("string or object with Name field")
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(v.to_string())
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            // Try to extract "Name" field
            while let Some(key) = map.next_key::<String>()? {
                if key.eq_ignore_ascii_case("Name") {
                    return map.next_value();
                }
            }
            Ok(String::new())
        }
    }

    deserializer.deserialize_any(StringOrObject)
}

/// Helper to deserialize an optional field that could be a string or an object with a "Name" field.
fn deserialize_option_string_or_object<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::{self, MapAccess, Visitor};
    use std::fmt;

    struct OptionStringOrObject;

    impl<'de> Visitor<'de> for OptionStringOrObject {
        type Value = Option<String>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("string, null, or object with Name field")
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(v.to_string()))
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            // Try to extract "Name" field
            while let Some(key) = map.next_key::<String>()? {
                if key.eq_ignore_ascii_case("Name") {
                    return Ok(Some(map.next_value()?));
                }
            }
            Ok(None)
        }
    }

    deserializer.deserialize_any(OptionStringOrObject)
}

/// A single name that Jellyfin may encode as a bare string or as an object
/// carrying a `Name` field. Used for list elements like the entries of
/// `Genres`, which 12.x may return as `[{"Name": "..."}]`.
#[derive(Debug, Clone)]
struct Name(String);

impl<'de> serde::Deserialize<'de> for Name {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{self, MapAccess, Visitor};
        use std::fmt;

        struct NameVisitor;

        impl<'de> Visitor<'de> for NameVisitor {
            type Value = Name;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string or an object with a Name field")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Name, E> {
                Ok(Name(v.to_string()))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Name, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut found = None;
                // Consume every key so the surrounding stream stays aligned.
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("Name") && found.is_none() {
                        found = Some(map.next_value::<String>()?);
                    } else {
                        let _ = map.next_value::<de::IgnoredAny>()?;
                    }
                }
                Ok(Name(found.unwrap_or_default()))
            }
        }

        deserializer.deserialize_any(NameVisitor)
    }
}

/// A single `AlbumArtists` element: Jellyfin 12.x sends `{Name, Id}`
/// objects, but older/simpler servers send bare strings (no id).
#[derive(Debug, Clone)]
struct ArtistRef {
    name: Option<String>,
    id: Option<String>,
}

impl<'de> serde::Deserialize<'de> for ArtistRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{self, MapAccess, Visitor};
        use std::fmt;

        struct ArtistRefVisitor;

        impl<'de> Visitor<'de> for ArtistRefVisitor {
            type Value = ArtistRef;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string or an object with Name/Id fields")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<ArtistRef, E> {
                Ok(ArtistRef {
                    name: Some(v.to_string()),
                    id: None,
                })
            }

            fn visit_none<E: de::Error>(self) -> Result<ArtistRef, E> {
                Ok(ArtistRef {
                    name: None,
                    id: None,
                })
            }

            fn visit_unit<E: de::Error>(self) -> Result<ArtistRef, E> {
                Ok(ArtistRef {
                    name: None,
                    id: None,
                })
            }

            fn visit_map<A>(self, mut map: A) -> Result<ArtistRef, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut name = None;
                let mut id = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("Name") && name.is_none() {
                        name = map.next_value::<String>().ok();
                    } else if key.eq_ignore_ascii_case("Id") && id.is_none() {
                        // Tolerate null / non-string ids by skipping them.
                        id = map.next_value::<Option<String>>().ok().flatten();
                    } else {
                        let _ = map.next_value::<de::IgnoredAny>()?;
                    }
                }
                Ok(ArtistRef { name, id })
            }
        }

        deserializer.deserialize_any(ArtistRefVisitor)
    }
}

/// Jellyfin's `AlbumArtists` list in one pass: names for display, ids for
/// the scan's artist→album tie reconciliation. A JSON `null` is tolerated
/// as empty.
#[derive(Debug, Clone, Default)]
pub struct AlbumArtists {
    pub names: Vec<String>,
    pub ids: Vec<String>,
}

fn deserialize_album_artists<'de, D>(deserializer: D) -> Result<AlbumArtists, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Option<Vec<ArtistRef>> as serde::Deserialize>::deserialize(deserializer)?;
    let mut names = Vec::new();
    let mut ids = Vec::new();
    for artist in raw.into_iter().flatten() {
        names.extend(artist.name);
        ids.extend(artist.id);
    }
    Ok(AlbumArtists { names, ids })
}

/// `Vec<String>` (a JSON `null` is tolerated as empty) where each element may
/// be a string or a `{Name}` object.
fn deserialize_name_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Option<Vec<Name>> as serde::Deserialize>::deserialize(deserializer)?;
    Ok(raw.unwrap_or_default().into_iter().map(|n| n.0).collect())
}

/// Subset of Jellyfin's `BaseItemDto` relevant to music.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct BaseItemDto {
    #[serde(default, deserialize_with = "deserialize_string_or_object")]
    pub r#type: String,
    #[serde(default, deserialize_with = "deserialize_string_or_object")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_object")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_string_or_object")]
    pub overview: String,
    #[serde(default)]
    pub production_year: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_name_list")]
    pub genres: Vec<String>,
    /// Track number (for `Audio` items).
    #[serde(default)]
    pub index_number: Option<u32>,
    /// Disc number (for `Audio` items).
    #[serde(default)]
    pub parent_index_number: Option<u32>,
    /// .NET ticks (100ns each).
    #[serde(default)]
    pub run_time_ticks: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_option_string_or_object")]
    pub album: Option<String>,
    #[serde(default, deserialize_with = "deserialize_option_string_or_object")]
    pub album_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_option_string_or_object")]
    pub album_artist: Option<String>,
    /// Album artists: names for display, ids for the scan's artist→album tie
    /// reconciliation (12.x sends `[{"Name": "...", "Id": "..."}]`).
    #[serde(default, deserialize_with = "deserialize_album_artists")]
    pub album_artists: AlbumArtists,
    #[serde(default, deserialize_with = "deserialize_option_string_or_object")]
    pub artist: Option<String>,
    #[serde(default)]
    pub artist_count: Option<u32>,
    #[serde(default)]
    pub album_count: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_option_string_or_object")]
    pub collection_type: Option<String>,
    /// Loudness normalization gain (dB), relative to -18 LUFS (ReplayGain 2.0
    /// reference). Present on `Audio` items; on an album it is the album gain.
    #[serde(default)]
    pub normalization_gain: Option<f32>,
    /// Album normalization gain (dB), inherited by each track from its parent
    /// album. Preferred during playback (see `Track::normalization_gain_db`).
    #[serde(default)]
    pub album_normalization_gain: Option<f32>,
}

/// A paged list of items (`{Items, TotalRecordCount}`).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct ItemsResult {
    #[serde(default)]
    pub items: Vec<BaseItemDto>,
    #[serde(default)]
    pub total_record_count: Option<u32>,
}

impl BaseItemDto {
    /// Jellyfin .NET ticks (100ns) → std `Duration`.
    fn duration(&self) -> Option<Duration> {
        self.run_time_ticks
            .filter(|t| *t > 0)
            .map(|t| Duration::from_nanos(t as u64 * 100))
    }

    /// Best-available artist name (album artists → album artist → artist).
    fn first_artist(&self) -> String {
        self.album_artists
            .names
            .first()
            .cloned()
            .or_else(|| self.album_artist.clone())
            .or_else(|| self.artist.clone())
            .unwrap_or_default()
    }

    pub fn to_track(&self, source: SourceId) -> Track {
        Track {
            id: ItemId::new(self.id.clone()),
            source,
            title: self.name.clone(),
            track_number: self.index_number,
            disc_number: self.parent_index_number,
            duration: self.duration().unwrap_or_default(),
            album: self.album.clone().unwrap_or_default(),
            album_id: self.album_id.as_ref().map(|id| ItemId::new(id.clone())),
            artist: self.first_artist(),
            artist_id: None,
            year: self.production_year,
            genre: self.genres.first().cloned(),
            format: None,
            image_url: None,
            normalization_gain: self.normalization_gain,
            album_normalization_gain: self.album_normalization_gain,
        }
    }

    pub fn to_album(&self, source: SourceId) -> Album {
        Album {
            id: ItemId::new(self.id.clone()),
            source,
            title: self.name.clone(),
            artist: self.first_artist(),
            artist_id: None,
            artist_ids: self
                .album_artists
                .ids
                .iter()
                .map(|id| ItemId::new(id.clone()))
                .collect(),
            year: self.production_year,
            genre: self.genres.first().cloned(),
            track_count: None,
            duration: self.duration(),
            image_url: None,
        }
    }

    pub fn to_artist(&self, source: SourceId) -> Artist {
        Artist {
            id: ItemId::new(self.id.clone()),
            source,
            name: self.name.clone(),
            album_count: self.album_count,
            biography: if self.overview.is_empty() {
                None
            } else {
                Some(self.overview.clone())
            },
            image_url: None,
        }
    }

    pub fn to_library(&self) -> Library {
        Library {
            id: ItemId::new(self.id.clone()),
            name: self.name.clone(),
        }
    }
}
#[cfg(test)]
mod name_list_tests {
    use super::ItemsResult;
    use impulse_core::SourceId;

    fn src() -> SourceId {
        SourceId::jellyfin("test")
    }

    /// Regression for the "invalid type: map, expected a string" bug: Jellyfin
    /// 12.x returns `AlbumArtists` / `ArtistItems` as arrays of objects
    /// (`[{"Name": "...", "Id": "..."}]`), not arrays of strings.
    #[test]
    fn album_artists_as_objects_deserialize() {
        let json = r#"{
            "Items": [{
                "Name": "4 Your Eyez Only",
                "Id": "album123",
                "Type": "MusicAlbum",
                "AlbumArtist": "J. Cole",
                "AlbumArtists": [{"Name": "J. Cole", "Id": "artist123"}],
                "Genres": null
            }],
            "TotalRecordCount": 1
        }"#;
        let result: ItemsResult =
            serde_json::from_str(json).expect("object-form AlbumArtists must deserialize");
        let item = &result.items[0];
        assert_eq!(item.album_artists.names, vec!["J. Cole".to_string()]);
        // first_artist() pulls from album_artists.
        let album = item.to_album(src());
        assert_eq!(album.artist, "J. Cole");
        assert_eq!(album.title, "4 Your Eyez Only");
    }

    /// Multiple object-form artists collapse to their names in order.
    #[test]
    fn album_artists_multiple_objects() {
        let json = r#"{
            "Items": [{
                "Name": "Collab",
                "Id": "a",
                "AlbumArtists": [
                    {"Name": "Artist One", "Id": "1"},
                    {"Name": "Artist Two", "Id": "2"}
                ]
            }]
        }"#;
        let result: ItemsResult = serde_json::from_str(json).unwrap();
        assert_eq!(
            result.items[0].album_artists.names,
            vec!["Artist One".to_string(), "Artist Two".to_string()]
        );
        // The scan keys artist→album ties on these ids.
        assert_eq!(
            result.items[0].album_artists.ids,
            vec!["1".to_string(), "2".to_string()]
        );
    }

    /// Elements without an `Id` (bare strings, id-less objects) contribute no
    /// tie; the rest of the list still parses.
    #[test]
    fn album_artist_ids_skip_entries_without_id() {
        let json = r#"{
            "Items": [{
                "Name": "X",
                "Id": "a",
                "AlbumArtists": ["Solo", {"Name": "No Id"}, {"Name": "Real", "Id": "r1"}]
            }]
        }"#;
        let result: ItemsResult = serde_json::from_str(json).unwrap();
        assert_eq!(result.items[0].album_artists.ids, vec!["r1".to_string()]);
        // Names still deserialize for display.
        assert_eq!(
            result.items[0].album_artists.names,
            vec!["Solo".to_string(), "No Id".to_string(), "Real".to_string()]
        );
    }

    /// A missing `AlbumArtists` field yields no ids (and no error).
    #[test]
    fn album_artist_ids_default_to_empty() {
        let json = r#"{"Items": [{ "Name": "X", "Id": "a" }]}"#;
        let result: ItemsResult = serde_json::from_str(json).unwrap();
        assert!(result.items[0].album_artists.ids.is_empty());
    }

    /// String-form `AlbumArtists` (older/simpler servers) must still work.
    #[test]
    fn album_artists_as_strings_still_work() {
        let json = r#"{
            "Items": [{ "Name": "X", "Id": "a", "AlbumArtists": ["Solo Artist"] }]
        }"#;
        let result: ItemsResult = serde_json::from_str(json).unwrap();
        assert_eq!(
            result.items[0].album_artists.names,
            vec!["Solo Artist".to_string()]
        );
    }

    /// `Genres` may be null, a list of strings, or (defensively) a list of
    /// objects; all must deserialize without erroring the whole item.
    #[test]
    fn genres_tolerates_null_strings_and_objects() {
        for (genres, expected) in [
            ("null", Vec::<String>::new()),
            (
                r#"["Rock", "Hip-Hop"]"#,
                vec!["Rock".to_string(), "Hip-Hop".to_string()],
            ),
            (r#"[{"Name": "Jazz"}]"#, vec!["Jazz".to_string()]),
        ] {
            let json = format!(r#"{{"Items": [{{"Name": "X", "Id": "a", "Genres": {genres}}}]}}"#);
            let result: ItemsResult =
                serde_json::from_str(&json).unwrap_or_else(|e| panic!("genres={genres}: {e}"));
            assert_eq!(result.items[0].genres, expected, "genres={genres}");
        }
    }
}
