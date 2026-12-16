//! Core music domain types.

use crate::id::{ItemId, SourceId};
use std::time::Duration;

/// Describes the decoded audio format of a track — the audiophile visibility
/// the UI surfaces (e.g. "FLAC 24/96").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioFormat {
    pub codec: String,
    pub bit_depth: Option<u16>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bitrate_kbps: Option<u32>,
}

impl AudioFormat {
    /// Short human label, e.g. `FLAC 24/96` or `MP3 320`.
    pub fn label(&self) -> String {
        let mut parts = vec![self.codec.to_uppercase()];
        match (self.bit_depth, self.sample_rate) {
            (Some(bits), Some(rate)) => parts.push(format!("{bits}/{rate}")),
            (Some(bits), None) => parts.push(format!("{bits}-bit")),
            (None, Some(rate)) => parts.push(format!("{}kHz", rate / 1000)),
            (None, None) => {
                if let Some(kbps) = self.bitrate_kbps {
                    parts.push(format!("{kbps}k"));
                }
            }
        }
        parts.join(" ")
    }
}

/// Safety ceiling (dB) on the normalization gain applied during playback.
///
/// Realistic library values (ReplayGain tags, Jellyfin LUFS scans) sit well
/// within this range; the ceiling only bounds pathological measurements (a
/// near-silent track reporting +40 dB, say) that would otherwise distort or
/// endanger headphones.
///
/// To switch to attenuation-only normalization — if boosting ever causes
/// audible distortion — clamp the upper bound to `0.0` here: quiet tracks then
/// play at their original level instead of being boosted.
pub const NORMALIZATION_GAIN_LIMIT_DB: f32 = 12.0;

/// A single playable audio track.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: ItemId,
    pub source: SourceId,
    pub title: String,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub duration: Duration,
    pub album: String,
    pub album_id: Option<ItemId>,
    pub artist: String,
    pub artist_id: Option<ItemId>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub format: Option<AudioFormat>,
    pub image_url: Option<String>,
    /// Loudness normalization gain (dB) reported by the server for this track
    /// (ReplayGain tag or Jellyfin's LUFS scan); `None` when unmeasured.
    pub normalization_gain: Option<f32>,
    /// Album-level normalization gain (dB). Preferred over
    /// [`Self::normalization_gain`] when present: one gain for the whole album
    /// preserves its internal dynamics while matching loudness across albums.
    pub album_normalization_gain: Option<f32>,
}

impl Track {
    /// The normalization gain (dB) to apply to this track during playback.
    ///
    /// Album gain is preferred over track gain: a single album-wide gain keeps
    /// the album's internal dynamics intact and stays constant across the album
    /// (so track-to-track level changes are seamless) while matching loudness
    /// between albums. Falls back to the track gain when the album value is
    /// absent. Clamped to [`NORMALIZATION_GAIN_LIMIT_DB`]. Returns `None` when
    /// the server reported neither, and playback then proceeds unaltered.
    pub fn normalization_gain_db(&self) -> Option<f32> {
        let gain = self.album_normalization_gain.or(self.normalization_gain)?;
        Some(gain.clamp(-NORMALIZATION_GAIN_LIMIT_DB, NORMALIZATION_GAIN_LIMIT_DB))
    }
}

/// An album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub id: ItemId,
    pub source: SourceId,
    pub title: String,
    pub artist: String,
    pub artist_id: Option<ItemId>,
    /// Ids of every album artist credited on this album (Jellyfin
    /// `AlbumArtists[].Id`); empty when the server sent names only. The scan
    /// uses these to flag which artists have albums tied to them.
    pub artist_ids: Vec<ItemId>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub track_count: Option<u32>,
    pub duration: Option<Duration>,
    pub image_url: Option<String>,
}

/// An artist. Jellyfin 12.x stores artist metadata in the People table:
/// `Overview` maps to `biography`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artist {
    pub id: ItemId,
    pub source: SourceId,
    pub name: String,
    pub album_count: Option<u32>,
    pub biography: Option<String>,
    pub image_url: Option<String>,
}

/// A playlist. Jellyfin 12.x playlists are relational (`LinkedChildren`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    pub id: ItemId,
    pub source: SourceId,
    pub name: String,
    pub track_count: Option<u32>,
    pub image_url: Option<String>,
    pub owner: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{ItemId, SourceId};

    /// A Track whose only meaningful fields for [`Track::normalization_gain_db`]
    /// are the two gains; everything else is filler.
    fn track_with_gains(track: Option<f32>, album: Option<f32>) -> Track {
        Track {
            id: ItemId::new("t1"),
            source: SourceId::jellyfin("s"),
            title: String::new(),
            track_number: None,
            disc_number: None,
            duration: Duration::from_secs(0),
            album: String::new(),
            album_id: None,
            artist: String::new(),
            artist_id: None,
            year: None,
            genre: None,
            format: None,
            image_url: None,
            normalization_gain: track,
            album_normalization_gain: album,
        }
    }

    #[test]
    fn album_gain_is_preferred_over_track_gain() {
        // Album-wide gain wins so intra-album dynamics survive and the level
        // stays constant across an album (seamless track-to-track changes).
        let t = track_with_gains(Some(-6.0), Some(-2.5));
        assert_eq!(t.normalization_gain_db(), Some(-2.5));
    }

    #[test]
    fn falls_back_to_track_gain_when_album_absent() {
        let t = track_with_gains(Some(-6.0), None);
        assert_eq!(t.normalization_gain_db(), Some(-6.0));
    }

    #[test]
    fn none_when_the_server_reported_neither() {
        let t = track_with_gains(None, None);
        assert_eq!(t.normalization_gain_db(), None);
    }

    #[test]
    fn clamps_pathological_values_to_the_safety_limit() {
        // A near-silent track can report an enormous gain; bound both ways so
        // normalization can't distort or endanger headphones.
        let loud = track_with_gains(Some(-40.0), None);
        assert_eq!(
            loud.normalization_gain_db(),
            Some(-NORMALIZATION_GAIN_LIMIT_DB)
        );
        let quiet = track_with_gains(Some(40.0), None);
        assert_eq!(
            quiet.normalization_gain_db(),
            Some(NORMALIZATION_GAIN_LIMIT_DB)
        );
    }

    #[test]
    fn realistic_values_pass_through_unchanged() {
        // Real library values (e.g. the +2.18/+2.20 pair seen on a live server)
        // sit well inside the limit and are applied as-is.
        let t = track_with_gains(Some(2.18), Some(2.2));
        assert_eq!(t.normalization_gain_db(), Some(2.2));
    }
}
