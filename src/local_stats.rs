//! Local listening statistics persisted on disk: most played tracks, top artists,
//! and forgotten favorites for Home personalization without extra API calls.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::model::Track;

const MAX_TRACKS: usize = 250;
const RETENTION_SECS: u64 = 90 * 86_400;
const REDISCOVER_AGE_SECS: u64 = 14 * 86_400;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StatEntry {
    track: Track,
    timestamps: Vec<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StatsStore {
    #[serde(default)]
    entries: HashMap<String, StatEntry>,
}

impl StatsStore {
    fn record_at(&mut self, track: &Track, now: u64) {
        if track.id.is_empty() || track.title.is_empty() {
            return;
        }
        let cutoff = now.saturating_sub(RETENTION_SECS);
        let entry = self
            .entries
            .entry(track.id.clone())
            .or_insert_with(|| StatEntry { track: track.clone(), timestamps: Vec::new() });
        entry.track = track.clone();
        entry.timestamps.retain(|&t| t >= cutoff);
        entry.timestamps.push(now);
        self.trim();
    }

    fn trim(&mut self) {
        while self.entries.len() > MAX_TRACKS {
            let evict = self
                .entries
                .iter()
                .min_by_key(|(_, e)| (e.timestamps.len(), e.timestamps.last().copied().unwrap_or(0)))
                .map(|(k, _)| k.clone());
            let Some(k) = evict else { break };
            self.entries.remove(&k);
        }
    }

    fn snapshot_at(&self, now: u64, limit: usize) -> Snapshot {
        let week_cutoff = now.saturating_sub(7 * 86_400);
        let month_cutoff = now.saturating_sub(30 * 86_400);
        let rediscover_cutoff = now.saturating_sub(REDISCOVER_AGE_SECS);

        let mut scored: Vec<(usize, usize, u64, &Track)> = self
            .entries
            .values()
            .filter_map(|e| {
                let week = e.timestamps.iter().filter(|&&t| t >= week_cutoff).count();
                let month = e.timestamps.iter().filter(|&&t| t >= month_cutoff).count();
                let last = e.timestamps.last().copied()?;
                let score = if week > 0 { week } else { month };
                (score > 0).then_some((score, e.timestamps.len(), last, &e.track))
            })
            .collect();
        scored.sort_by(|a, b| (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2)));
        let top_tracks = scored.into_iter().take(limit).map(|(c, _, _, t)| (t.clone(), c)).collect();

        let mut artists: HashMap<&str, usize> = HashMap::new();
        for e in self.entries.values() {
            let count = e.timestamps.iter().filter(|&&t| t >= month_cutoff).count();
            if count == 0 {
                continue;
            }
            if let Some(primary) = e.track.artists.first()
                && !primary.name.is_empty()
            {
                *artists.entry(primary.name.as_str()).or_default() += count;
            }
        }
        let mut top_artists: Vec<(String, usize)> = artists.into_iter().map(|(a, c)| (a.to_owned(), c)).collect();
        top_artists.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top_artists.truncate(limit);

        let mut forgotten: Vec<(u64, usize, &Track)> = self
            .entries
            .values()
            .filter_map(|e| {
                let last = e.timestamps.last().copied()?;
                (e.timestamps.len() >= 2 && last <= rediscover_cutoff).then_some((last, e.timestamps.len(), &e.track))
            })
            .collect();
        forgotten.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let rediscover = forgotten.into_iter().take(limit).map(|(_, _, t)| t.clone()).collect();

        Snapshot { top_tracks, top_artists, rediscover }
    }
}

pub struct Snapshot {
    pub top_tracks: Vec<(Track, usize)>,
    pub top_artists: Vec<(String, usize)>,
    pub rediscover: Vec<Track>,
}

struct Holder {
    path: PathBuf,
    store: StatsStore,
}

static STATE: OnceLock<Mutex<Holder>> = OnceLock::new();

pub fn init(data_dir: &Path) {
    let path = data_dir.join("listening_stats.json");
    let store = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let _ = STATE.set(Mutex::new(Holder { path, store }));
}

pub fn record_play(track: &Track) {
    let Some(lock) = STATE.get() else { return };
    let Ok(mut guard) = lock.lock() else { return };
    guard.store.record_at(track, crate::unix_secs());
    let path = guard.path.clone();
    let Ok(json) = serde_json::to_string(&guard.store) else { return };
    drop(guard);
    let tmp = path.with_extension("json.part");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn snapshot(limit: usize) -> Option<Snapshot> {
    let guard = STATE.get()?.lock().ok()?;
    let snap = guard.store.snapshot_at(crate::unix_secs(), limit);
    if snap.top_tracks.is_empty() && snap.top_artists.is_empty() && snap.rediscover.is_empty() {
        None
    } else {
        Some(snap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Link;

    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artists: vec![Link { name: artist.into(), id: None }],
            ..Default::default()
        }
    }

    #[test]
    fn records_plays_ranks_artists_and_picks_forgotten_favorites() {
        let mut s = StatsStore::default();
        let now = 100 * 86_400;
        let a = track("a", "Song A", "Artist One");
        let b = track("b", "Song B", "Artist One");
        let old = track("c", "Old Gem", "Artist Two");

        s.record_at(&a, now - 100);
        s.record_at(&a, now - 50);
        s.record_at(&b, now - 200);
        // Played twice 20 days ago -> appears in rediscover (>= 14d ago, >= 2 plays).
        s.record_at(&old, now - 20 * 86_400 - 10);
        s.record_at(&old, now - 20 * 86_400);

        let snap = s.snapshot_at(now, 8);
        assert_eq!(snap.top_tracks.first().map(|(t, c)| (t.id.as_str(), *c)), Some(("a", 2)));
        assert_eq!(snap.top_artists.first(), Some(&("Artist One".to_owned(), 3)));
        assert_eq!(snap.rediscover.first().map(|t| t.id.as_str()), Some("c"));
    }
}
