//! DJ-style AutoMix analysis and playlist ordering: beat/BPM & energy estimation,
//! phrase-aligned crossfade sizing, tempo-match ratios, and energy-smooth ordering.

use std::sync::Arc;
use std::time::Duration;

use rodio::Source;

use crate::model::Track;
use crate::stream::{self, Shared};

/// Summary of a track's rhythmic pulse and perceived energy around a mix point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackMix {
    pub bpm: Option<f32>,
    /// RMS energy normalized into roughly 0..1.
    pub energy: f32,
}

/// Normalize a candidate tempo into the ergonomic DJ mixing octave `[70, 170]` BPM.
pub fn normalize_bpm(mut bpm: f32) -> f32 {
    if !bpm.is_finite() || bpm <= 0.0 {
        return 120.0;
    }
    while bpm < 70.0 {
        bpm *= 2.0;
    }
    while bpm > 170.0 {
        bpm *= 0.5;
    }
    bpm
}

/// Estimate BPM from evenly spaced RMS frame levels sampled at `frame_hz`.
pub fn estimate_bpm_from_envelope(levels: &[f32], frame_hz: f32) -> Option<f32> {
    if levels.len() < 40 || frame_hz <= 0.0 {
        return None;
    }
    // Positive half-wave flux highlights kick/snare attacks cleanly.
    let mut flux = Vec::with_capacity(levels.len() - 1);
    let mut flux_sum = 0.0f32;
    for w in levels.windows(2) {
        let d = (w[1] - w[0]).max(0.0);
        flux.push(d);
        flux_sum += d;
    }
    let mean = flux_sum / flux.len() as f32;
    if mean <= 1e-4 {
        return None;
    }
    for x in &mut flux {
        *x -= mean;
    }

    let min_lag = ((frame_hz * 60.0 / 170.0).round() as usize).max(2);
    let max_lag = ((frame_hz * 60.0 / 70.0).round() as usize).min(flux.len() / 2);
    if min_lag >= max_lag {
        return None;
    }

    let autocorr = |lag: usize| -> f32 {
        let count = flux.len() - lag;
        let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
        for (&a, &b) in flux[..count].iter().zip(&flux[lag..]) {
            dot += a * b;
            na += a * a;
            nb += b * b;
        }
        let denom = (na * nb).sqrt();
        if denom > 1e-6 { dot / denom } else { 0.0 }
    };

    let mut best_lag = min_lag;
    let mut best_score = 0.0f32;
    for lag in min_lag..=max_lag {
        let corr = autocorr(lag);
        if corr > best_score {
            best_score = corr;
            best_lag = lag;
        }
    }

    if best_score < 0.14 {
        return None;
    }
    // Check half-lag octave preference if periodicity strongly favors double-time.
    let half_lag = best_lag / 2;
    if half_lag >= min_lag {
        let bpm_full = frame_hz * 60.0 / best_lag as f32;
        let bpm_half = frame_hz * 60.0 / half_lag as f32;
        if bpm_full < 85.0 && bpm_half <= 170.0 && autocorr(half_lag) > best_score * 0.85 {
            return Some(normalize_bpm(bpm_half));
        }
    }
    Some(normalize_bpm(frame_hz * 60.0 / best_lag as f32))
}

/// Inspect a `Tail` ring of RMS levels recorded over `window_secs` seconds.
pub fn analyze_tail_levels(levels: &[f32], window_secs: f32) -> TrackMix {
    if levels.is_empty() || window_secs <= 0.0 {
        return TrackMix { bpm: None, energy: 0.35 };
    }
    let frame_hz = levels.len() as f32 / window_secs;
    let sum_sq: f32 = levels.iter().map(|&v| v * v).sum();
    let energy = (sum_sq / levels.len() as f32).sqrt().clamp(0.0, 1.0);
    let bpm = estimate_bpm_from_envelope(levels, frame_hz);
    TrackMix { bpm, energy }
}

/// Analyze an already-buffered intro slice (`max_scan` from `skip`) of an incoming
/// stream to estimate its BPM and energy without blocking on network reads.
pub fn analyze_head_bpm(shared: &Arc<Shared>, skip: Duration, max_scan: Duration) -> Option<TrackMix> {
    if max_scan < Duration::from_secs(3) {
        return None;
    }
    let decoder = stream::decoder(shared.clone(), false).ok()?;
    let ch = decoder.channels().get().max(1) as usize;
    let sr = decoder.sample_rate().get().max(1) as usize;
    let hop = (sr / 50).max(1) * ch; // 20 ms envelope frames (50 Hz)
    let skip_samples = ((skip.as_secs_f64() * sr as f64) as usize).saturating_mul(ch);
    let max_samples = ((max_scan.as_secs_f64() * sr as f64) as usize).saturating_mul(ch);

    let mut frame_levels = Vec::with_capacity(450);
    let mut block_sq = 0.0f64;
    let mut block_count = 0usize;
    for s in decoder.skip(skip_samples).take(max_samples) {
        let f = f64::from(s);
        block_sq += f * f;
        block_count += 1;
        if block_count >= hop {
            frame_levels.push((block_sq / block_count as f64).sqrt() as f32);
            block_sq = 0.0;
            block_count = 0;
        }
    }

    if frame_levels.len() < 45 {
        return None;
    }
    let secs = frame_levels.len() as f32 / 50.0;
    Some(analyze_tail_levels(&frame_levels, secs))
}

/// Compute a beat-matched speed multiplier for the incoming track to meet `out_bpm`,
/// accounting for half/double-time BPM octaves and clamping to gentle `±8%` shifts.
pub fn tempo_match_ratio(out_bpm: Option<f32>, in_bpm: Option<f32>) -> f32 {
    let (Some(out_b), Some(in_b)) = (out_bpm, in_bpm) else {
        return 1.0;
    };
    if !out_b.is_finite() || !in_b.is_finite() || out_b <= 10.0 || in_b <= 10.0 {
        return 1.0;
    }
    let candidates = [out_b / in_b, (out_b * 2.0) / in_b, out_b / (in_b * 2.0)];
    let best = candidates
        .into_iter()
        .filter(|r| r.is_finite() && *r > 0.0)
        .min_by(|a, b| (a - 1.0).abs().total_cmp(&(b - 1.0).abs()))
        .unwrap_or(1.0);

    // Beyond ±10% tempo differences would sound unnatural even when glides are smoothed;
    // within ±8% it sounds like a seamless DJ beatmatch.
    if (best - 1.0).abs() <= 0.10 {
        best.clamp(0.92, 1.08)
    } else {
        1.0
    }
}

/// Snap a base crossfade duration to an even musical phrase (`4, 8, 12, 16, 24, 32` beats)
/// derived from the active BPMs, bounded to `[2500, 12000]` ms.
pub fn phrase_crossfade_ms(base_ms: u32, out_bpm: Option<f32>, in_bpm: Option<f32>) -> u32 {
    let base_ms = base_ms.clamp(2500, 12000);
    let bpm = match (out_bpm, in_bpm) {
        (Some(o), Some(i)) if (o / i - 1.0).abs() <= 0.12 => 0.5 * (o + i),
        (Some(o), _) => o,
        (_, Some(i)) => i,
        (None, None) => return base_ms,
    };
    let beat_ms = 60_000.0 / bpm.clamp(65.0, 175.0);
    let phrases = [4.0f32, 8.0, 12.0, 16.0, 24.0, 32.0];
    let target = base_ms as f32;
    let snapped = phrases
        .into_iter()
        .map(|beats| (beats * beat_ms).round())
        .filter(|&ms| (2500.0..=12000.0).contains(&ms))
        .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()));
    snapped.map(|ms| ms as u32).unwrap_or(base_ms)
}

/// Heuristic energy + groove signature when PCM isn't decoded yet.
fn mix_signature(track: &Track) -> (f32, f32) {
    // Deterministically infer a gentle flow anchor from metadata so reordered playlists
    // break up same-artist runs and shape a cohesive BPM/energy arc.
    let dur = track.duration.unwrap_or(210) as f32;
    let inferred_bpm = match dur {
        d if d < 165.0 => 126.0,
        d if d < 220.0 => 118.0,
        d if d < 280.0 => 108.0,
        _ => 98.0,
    };
    let hash = track.id.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(u32::from(b)));
    let energy = 0.28 + ((hash % 45) as f32) / 100.0;
    (inferred_bpm, energy)
}

/// Reorder playlist tracks for an AutoMix DJ set: avoids clustering same artists/tracks
/// back-to-back while maintaining smooth BPM & energy flow across transitions.
pub fn order_playlist_for_mix(tracks: &[Track]) -> Vec<Track> {
    if tracks.len() <= 2 {
        return tracks.to_vec();
    }
    let mut remaining: Vec<usize> = (0..tracks.len()).collect();
    let sigs: Vec<(f32, f32)> = tracks.iter().map(mix_signature).collect();

    // Start with the first upbeat/mid-energy opener rather than an abrupt outlier.
    let first_pos = remaining
        .iter()
        .enumerate()
        .min_by(|&(_, &a), &(_, &b)| {
            let ea = (sigs[a].1 - 0.45).abs();
            let eb = (sigs[b].1 - 0.45).abs();
            ea.total_cmp(&eb)
        })
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(tracks.len());
    let mut cur_idx = remaining.remove(first_pos);
    out.push(tracks[cur_idx].clone());

    let primary_artist = |t: &Track| {
        t.artists
            .first()
            .map(|a| a.name.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };

    while !remaining.is_empty() {
        let (cur_bpm, cur_energy) = sigs[cur_idx];
        let cur_artist = primary_artist(&tracks[cur_idx]);
        let progress = out.len() as f32 / tracks.len() as f32;
        // Subtle DJ energy wave: rise toward middle peak, glide cleanly toward set closer.
        let target_energy = 0.35 + 0.30 * (progress * std::f32::consts::PI).sin();

        let next_pos = remaining
            .iter()
            .enumerate()
            .min_by(|&(_, &a), &(_, &b)| {
                let cost = |idx: usize| -> f32 {
                    let (bpm, energy) = sigs[idx];
                    let ratio = tempo_match_ratio(Some(cur_bpm), Some(bpm));
                    let bpm_diff = if (ratio - 1.0).abs() > 1e-4 {
                        (ratio - 1.0).abs() * 12.0
                    } else {
                        ((cur_bpm - bpm).abs() / 60.0).min(1.5)
                    };
                    let energy_step = (cur_energy - energy).abs() * 2.2 + (energy - target_energy).abs() * 0.6;
                    let artist_penalty = if !cur_artist.is_empty() && primary_artist(&tracks[idx]) == cur_artist {
                        1.4
                    } else {
                        0.0
                    };
                    bpm_diff + energy_step + artist_penalty
                };
                cost(a).total_cmp(&cost(b))
            })
            .map(|(pos, _)| pos)
            .unwrap_or(0);

        cur_idx = remaining.remove(next_pos);
        out.push(tracks[cur_idx].clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Link;

    fn test_track(id: &str, artist: &str, duration_secs: u32) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            artists: vec![Link { name: artist.into(), id: None }],
            duration: Some(duration_secs),
            ..Default::default()
        }
    }

    #[test]
    fn estimate_bpm_detects_120_bpm_pulse() {
        // 50 Hz envelope for 8 seconds = 400 frames; 120 BPM = pulse every 25 frames (0.5 s).
        let levels: Vec<f32> = (0..400)
            .map(|i| {
                let phase = i % 25;
                if phase == 0 {
                    0.9
                } else if phase < 5 {
                    0.45 - phase as f32 * 0.08
                } else {
                    0.12
                }
            })
            .collect();
        let bpm = estimate_bpm_from_envelope(&levels, 50.0).expect("120 BPM detected");
        assert!((bpm - 120.0).abs() < 3.0, "expected ~120 BPM, got {bpm}");
    }

    #[test]
    fn tempo_match_handles_octave_and_out_of_range() {
        // 124 BPM into 120 BPM -> ratio ~1.033 (within ±8%)
        let r = tempo_match_ratio(Some(124.0), Some(120.0));
        assert!((r - 124.0 / 120.0).abs() < 0.002, "got {r}");

        // Half/double-time octave match: 128 BPM into 64 BPM -> double time matches 1.0
        let oct = tempo_match_ratio(Some(128.0), Some(64.0));
        assert!((oct - 1.0).abs() < 0.001, "got {oct}");

        // Wide clash (140 vs 96) stays untouched at 1.0
        assert!((tempo_match_ratio(Some(140.0), Some(96.0)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn phrase_crossfade_aligns_to_beats() {
        // At 120 BPM, 1 beat = 500 ms. Base 6000 ms snaps cleanly to 12 beats = 6000 ms;
        // base 7500 ms snaps to 16 beats = 8000 ms (or 12 beats = 6000 ms).
        let ms = phrase_crossfade_ms(7600, Some(120.0), Some(120.0));
        assert_eq!(ms, 8000);
        assert!((2500..=12000).contains(&ms));
    }

    #[test]
    fn order_playlist_separates_same_artist_and_flows_smoothly() {
        let a1 = test_track("t1", "Artist A", 200);
        let a2 = test_track("t2", "Artist A", 205);
        let b1 = test_track("t3", "Artist B", 198);
        let c1 = test_track("t4", "Artist C", 210);
        let ordered = order_playlist_for_mix(&[a1, a2, b1, c1]);
        assert_eq!(ordered.len(), 4);
        assert!(!ordered.windows(2).any(|w| w[0].artists[0].name == "Artist A" && w[1].artists[0].name == "Artist A"));
    }
}
