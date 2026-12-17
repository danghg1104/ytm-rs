//! DJ-style AutoMix analysis and playlist ordering: beat/BPM & energy estimation,
//! phrase-aligned crossfade sizing, tempo-match ratios, and energy-smooth ordering.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use realfft::RealFftPlanner;
use rodio::Source;
use serde::{Deserialize, Serialize};

use crate::model::Track;
use crate::stream::{self, Shared};

use super::{CrossfadeStyle, EqTrim, NextMixSpec};

/// Harmonic DJ key on the Camelot Wheel (`1A..=12A` Minor, `1B..=12B` Major).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CamelotKey {
    /// Position around the circle of fifths (`1..=12`).
    pub number: u8,
    /// `true` = Inner circle Minor (`A`), `false` = Outer circle Major (`B`).
    pub minor: bool,
}

impl CamelotKey {
    /// Build from pitch class (`0 = C .. 11 = B`) and mode (`minor`).
    pub fn from_pitch_class(pc: usize, minor: bool) -> Self {
        const MINOR: [u8; 12] = [5, 12, 7, 2, 9, 4, 11, 6, 1, 8, 3, 10];
        const MAJOR: [u8; 12] = [8, 3, 10, 5, 12, 7, 2, 9, 4, 11, 6, 1];
        let idx = pc % 12;
        Self { number: if minor { MINOR[idx] } else { MAJOR[idx] }, minor }
    }

    /// Standard DJ notation (`"8A"`, `"8B"`, `"12A"`, ...).
    pub fn code(self) -> String {
        format!("{}{}", self.number.clamp(1, 12), if self.minor { 'A' } else { 'B' })
    }

    /// Musical key name (`"Am"`, `"C"`, `"F#m"`, ...).
    #[allow(dead_code)]
    pub fn name(self) -> &'static str {
        const MINOR_NAMES: [&str; 12] = ["G#m", "D#m", "Bbm", "Fm", "Cm", "Gm", "Dm", "Am", "Em", "Bm", "F#m", "C#m"];
        const MAJOR_NAMES: [&str; 12] = ["B", "F#", "Db", "Ab", "Eb", "Bb", "F", "C", "G", "D", "A", "E"];
        let idx = (self.number.clamp(1, 12) - 1) as usize;
        if self.minor { MINOR_NAMES[idx] } else { MAJOR_NAMES[idx] }
    }

    /// Circular distance on the 12-hour Camelot dial (`0..=6`).
    pub fn dial_distance(self, other: Self) -> u8 {
        let a = i16::from(self.number.clamp(1, 12));
        let b = i16::from(other.number.clamp(1, 12));
        let d = (a - b).abs();
        d.min(12 - d) as u8
    }

    /// Harmonic compatibility score (`0..=100`):
    /// Exact (`100`), `±1` adjacent fifth (`90`), relative `A<->B` (`88`), `±2` boost (`65`), clash (`25`).
    pub fn compatibility(self, other: Self) -> u8 {
        if self == other {
            return 100;
        }
        let d = self.dial_distance(other);
        if self.minor == other.minor && d == 1 {
            90
        } else if d == 0 && self.minor != other.minor {
            88
        } else if self.minor == other.minor && d == 2 {
            65
        } else {
            25
        }
    }
}

/// Periodic kick/beat grid detected from low-band onset energy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BeatGrid {
    pub bpm: f32,
    /// Absolute timestamp (ms from track start) of the first aligned beat in the analyzed window.
    pub first_beat_ms: u32,
    /// Duration of one beat in milliseconds (`60_000.0 / bpm`).
    pub beat_ms: f32,
    /// Detection confidence (`0..=100`); below ~18 indicates non-rhythmic/ambient material.
    pub confidence: u8,
}

impl BeatGrid {
    /// Snap `target_ms` to the nearest beat timestamp on this grid.
    pub fn nearest_beat_ms(self, target_ms: u32) -> u32 {
        if !self.beat_ms.is_finite() || self.beat_ms <= 50.0 {
            return target_ms;
        }
        let delta = f64::from(target_ms) - f64::from(self.first_beat_ms);
        let n = (delta / f64::from(self.beat_ms)).round();
        (f64::from(self.first_beat_ms) + n * f64::from(self.beat_ms)).max(0.0).round() as u32
    }
}

/// Cached musical analysis for a track: BPM, Camelot key, energy, cue points, vocal map & waveform.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackAnalysis {
    pub bpm: Option<f32>,
    pub key: Option<CamelotKey>,
    pub energy: f32,
    pub cue_in_ms: u32,
    pub suggested_out_ms: Option<u32>,
    pub head_vocal: u8,
    pub tail_vocal: u8,
    pub head_peaks: Vec<u8>,
    pub tail_peaks: Vec<u8>,
    #[serde(default)]
    pub head_beat: Option<BeatGrid>,
    #[serde(default)]
    pub tail_beat: Option<BeatGrid>,
}

impl TrackAnalysis {
    /// Merge newly measured head or tail features into an existing cache record.
    pub fn merge_from(&mut self, other: TrackAnalysis, is_head: bool) {
        if other.bpm.is_some() {
            self.bpm = other.bpm;
        }
        if other.key.is_some() {
            self.key = other.key;
        }
        if is_head {
            if other.cue_in_ms > 0 {
                self.cue_in_ms = other.cue_in_ms;
            }
            if !other.head_peaks.is_empty() {
                self.head_peaks = other.head_peaks;
            }
            if other.head_vocal > 0 {
                self.head_vocal = other.head_vocal;
            }
            if other.head_beat.is_some() {
                self.head_beat = other.head_beat;
            }
        } else {
            if other.suggested_out_ms.is_some() {
                self.suggested_out_ms = other.suggested_out_ms;
            }
            if !other.tail_peaks.is_empty() {
                self.tail_peaks = other.tail_peaks;
            }
            if other.tail_vocal > 0 {
                self.tail_vocal = other.tail_vocal;
            }
            if other.tail_beat.is_some() {
                self.tail_beat = other.tail_beat;
            }
        }
        self.energy = if self.energy <= 0.0 {
            other.energy
        } else if other.energy > 0.0 {
            0.5 * (self.energy + other.energy)
        } else {
            self.energy
        };
    }

    /// Compact badge label for playlist / queue rows (`"124 BPM · 8A"`).
    pub fn badge(&self) -> Option<String> {
        let bpm = self.bpm.filter(|b| b.is_finite() && *b > 0.0);
        match (bpm, self.key) {
            (Some(b), Some(k)) => Some(format!("{b:.0} BPM · {}", k.code())),
            (Some(b), None) => Some(format!("{b:.0} BPM")),
            (None, Some(k)) => Some(k.code()),
            (None, None) => None,
        }
    }
}

/// Normalized (`0.0..=1.0`) bar grid lines and 4-bar phrase markers across a timeline window (`window_secs`).
pub fn beat_grid_positions(bpm: Option<f32>, window_secs: f32) -> Vec<(f32, bool)> {
    let Some(bpm) = bpm.filter(|b| b.is_finite() && *b > 0.0) else {
        return Vec::new();
    };
    if !window_secs.is_finite() || window_secs <= 0.5 {
        return Vec::new();
    }
    let bar_secs = 240.0 / bpm;
    let total_bars = (window_secs / bar_secs).floor() as usize;
    (1..=total_bars.min(64))
        .filter_map(|bar| {
            let frac = (bar as f32 * bar_secs) / window_secs;
            (frac > 0.01 && frac < 0.99).then_some((frac, bar % 4 == 0))
        })
        .collect()
}

pub const WAVEFORM_BINS: usize = 48;
const ANALYSIS_FFT_N: usize = 4096;

/// Krumhansl-Schmuckler tonal pitch-class profiles for Major and Minor keys (`C..B`).
const MAJOR_PROFILE: [f32; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR_PROFILE: [f32; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

fn pearson_12(a: &[f32; 12], b: &[f32; 12], rot: usize) -> f32 {
    let ma = a.iter().sum::<f32>() / 12.0;
    let mb = b.iter().sum::<f32>() / 12.0;
    let (mut num, mut da, mut db) = (0.0f32, 0.0f32, 0.0f32);
    for i in 0..12 {
        let xa = a[(i + rot) % 12] - ma;
        let xb = b[i] - mb;
        num += xa * xb;
        da += xa * xa;
        db += xb * xb;
    }
    let denom = (da * db).sqrt();
    if denom > 1e-6 { num / denom } else { 0.0 }
}

/// Analyze mono PCM (`sample_rate`) in 4096-sample frames via `realfft` to estimate
/// its Camelot musical key, average vocal density (`0..=255`), and per-chunk vocal ratios.
pub fn analyze_mono_spectrum(mono: &[f32], sample_rate: u32) -> (Option<CamelotKey>, u8, Vec<f32>) {
    if mono.len() < ANALYSIS_FFT_N || sample_rate < 8000 {
        return (None, 0, Vec::new());
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(ANALYSIS_FFT_N);
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut scratch = fft.make_scratch_vec();
    let window: Vec<f32> = (0..ANALYSIS_FFT_N)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / ANALYSIS_FFT_N as f32).cos())
        .collect();

    let sr = sample_rate as f32;
    let bin_hz = sr / ANALYSIS_FFT_N as f32;
    let mut chroma = [0.0f32; 12];
    let mut vocal_ratios = Vec::with_capacity(mono.len() / ANALYSIS_FFT_N);

    for chunk in mono.as_chunks::<ANALYSIS_FFT_N>().0 {
        for ((dst, &s), &w) in input.iter_mut().zip(chunk).zip(&window) {
            *dst = s * w;
        }
        if fft.process_with_scratch(&mut input, &mut output, &mut scratch).is_err() {
            continue;
        }
        let mut total_e = 0.0f32;
        let mut vocal_e = 0.0f32;
        for (k, c) in output.iter().enumerate().skip(1) {
            let hz = k as f32 * bin_hz;
            if hz > 8000.0 {
                break;
            }
            let mag_sq = c.re * c.re + c.im * c.im;
            if hz >= 50.0 {
                total_e += mag_sq;
                if (300.0..=3400.0).contains(&hz) {
                    vocal_e += mag_sq;
                }
            }
            if (65.0..=2100.0).contains(&hz) {
                let mag = mag_sq.sqrt();
                let midi = 69.0 + 12.0 * (hz / 440.0).log2();
                let nearest = midi.round();
                let pc = (nearest as i32).rem_euclid(12) as usize;
                let w = (-2.0 * (midi - nearest).powi(2)).exp();
                chroma[pc] += mag * w;
            }
        }
        let ratio = if total_e > 1e-8 { (vocal_e / total_e).sqrt().clamp(0.0, 1.0) } else { 0.0 };
        vocal_ratios.push(ratio);
    }

    let chroma_sum: f32 = chroma.iter().sum();
    let key = if chroma_sum > 1e-4 {
        let mut best_key = None;
        let mut best_corr = 0.15f32;
        for pc in 0..12 {
            let maj = pearson_12(&chroma, &MAJOR_PROFILE, pc);
            if maj > best_corr {
                best_corr = maj;
                best_key = Some(CamelotKey::from_pitch_class(pc, false));
            }
            let min = pearson_12(&chroma, &MINOR_PROFILE, pc);
            if min > best_corr {
                best_corr = min;
                best_key = Some(CamelotKey::from_pitch_class(pc, true));
            }
        }
        best_key
    } else {
        None
    };

    let avg_vocal = if vocal_ratios.is_empty() {
        0
    } else {
        let mean = vocal_ratios.iter().sum::<f32>() / vocal_ratios.len() as f32;
        (mean * 255.0).round().clamp(0.0, 255.0) as u8
    };
    (key, avg_vocal, vocal_ratios)
}

/// Downsample RMS/amplitude envelope values into `bins` normalized waveform peaks (`0..=255`).
pub fn downsample_peaks(levels: &[f32], bins: usize) -> Vec<u8> {
    if levels.is_empty() || bins == 0 {
        return Vec::new();
    }
    let count = bins.min(levels.len());
    let max_val = levels.iter().copied().fold(0.0f32, f32::max).max(1e-4);
    (0..count)
        .map(|i| {
            let start = i * levels.len() / count;
            let end = ((i + 1) * levels.len() / count).max(start + 1).min(levels.len());
            let peak = levels[start..end].iter().copied().fold(0.0f32, f32::max);
            ((peak / max_val) * 255.0).round().clamp(0.0, 255.0) as u8
        })
        .collect()
}

/// Locate a clean low-vocal outro/instrumental entry point from tail vocal chunk ratios (`scanned_from` offset).
pub fn find_low_vocal_tail_ms(
    vocal_ratios: &[f32],
    chunk_secs: f32,
    tail_rms: &[f32],
    tail_hz: f32,
    scanned_from: Duration,
) -> Option<u32> {
    if vocal_ratios.len() < 20 || chunk_secs <= 0.0 {
        return None;
    }
    // Need >= ~1.5s of sustained low vocal density without being near-silence.
    let win = (1.5 / chunk_secs).round().max(2.0) as usize;
    if vocal_ratios.len() <= win {
        return None;
    }
    for i in 0..=vocal_ratios.len() - win {
        let avg_vocal = vocal_ratios[i..i + win].iter().sum::<f32>() / win as f32;
        let t_secs = i as f32 * chunk_secs;
        let rms_idx = ((t_secs * tail_hz).round() as usize).min(tail_rms.len().saturating_sub(1));
        let rms = tail_rms.get(rms_idx).copied().unwrap_or(0.0);
        if avg_vocal < 0.42 && rms >= 0.025 {
            let at = scanned_from + Duration::from_secs_f32(t_secs);
            return Some(at.as_millis() as u32);
        }
    }
    None
}

fn default_true() -> bool {
    true
}

/// Per-pair custom DJ mix settings (`from_track_id -> to_track_id`), persisted on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualMix {
    /// Custom outgoing end timestamp in ms from the outgoing track's start (`None` = auto end).
    pub mix_out_ms: Option<u32>,
    /// Incoming cue-in timestamp in ms (`0` = start / auto smart cue).
    pub mix_in_ms: u32,
    /// Overlap crossfade duration in ms (`1000..=15000`).
    pub duration_ms: u32,
    /// Transition EQ / curve style for this pair.
    pub style: CrossfadeStyle,
    /// Outgoing track 3-band EQ multiplier during the overlap (`0..=150`, `100` = unity).
    #[serde(default)]
    pub out_eq: EqTrim,
    /// Incoming track 3-band EQ multiplier during the overlap (`0..=150`, `100` = unity).
    #[serde(default)]
    pub in_eq: EqTrim,
    /// Attenuate outgoing vocals (~160–2800 Hz) while incoming track enters so two vocals don't clash.
    #[serde(default = "default_true")]
    pub vocal_duck: bool,
}

impl Default for ManualMix {
    fn default() -> Self {
        Self {
            mix_out_ms: None,
            mix_in_ms: 0,
            duration_ms: 6000,
            style: CrossfadeStyle::BassSwap,
            out_eq: EqTrim::default(),
            in_eq: EqTrim::default(),
            vocal_duck: true,
        }
    }
}

impl ManualMix {
    pub fn clamped(mut self) -> Self {
        self.duration_ms = self.duration_ms.clamp(1000, 15_000);
        self.mix_out_ms = self.mix_out_ms.filter(|&ms| ms >= 2000);
        self.out_eq = self.out_eq.clamped();
        self.in_eq = self.in_eq.clamped();
        self
    }

    pub fn to_spec(self) -> NextMixSpec {
        let m = self.clamped();
        NextMixSpec {
            mix_out_ms: m.mix_out_ms,
            mix_in_ms: m.mix_in_ms,
            duration_ms: m.duration_ms,
            style: Some(m.style),
            out_eq: m.out_eq,
            in_eq: m.in_eq,
            vocal_duck: m.vocal_duck,
        }
    }
}

/// Stable map key for a directed transition between two tracks (`from -> to`).
pub fn pair_key(from_id: &str, to_id: &str) -> String {
    format!("{from_id}->{to_id}")
}

/// Summary of a track's rhythmic pulse and perceived energy around a mix point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackMix {
    pub bpm: Option<f32>,
    /// RMS energy normalized into roughly 0..1.
    pub energy: f32,
    /// Optional periodic beatgrid detected from the slice.
    pub beat: Option<BeatGrid>,
    /// Mid-band (`300–3400 Hz`) vocal presence density (`0..=255`).
    pub vocal: u8,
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
    let level_mean = levels.iter().sum::<f32>() / levels.len() as f32;
    if level_mean <= 1e-4 {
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
    // Reject flat ambient tones whose fractional hop-beating creates tiny periodic RMS ripples.
    if mean <= (level_mean * 0.018).max(1e-4) {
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

/// Extract a 50 Hz (20 ms) low-band (`<= 150 Hz`) RMS envelope isolating kick & bass transients.
fn kick_envelope(mono: &[f32], sample_rate: u32) -> Vec<f32> {
    if mono.is_empty() || sample_rate < 400 {
        return Vec::new();
    }
    let dt = 1.0 / sample_rate as f32;
    let rc = 1.0 / (std::f32::consts::TAU * 150.0);
    let alpha = dt / (rc + dt);
    let hop = (sample_rate as usize / 50).max(1);
    let mut env = Vec::with_capacity(mono.len() / hop + 1);
    let mut lp = 0.0f32;
    let mut sq = 0.0f32;
    let mut n = 0usize;
    for &s in mono {
        lp += alpha * (s - lp);
        sq += lp * lp;
        n += 1;
        if n >= hop {
            env.push((sq / n as f32).sqrt());
            sq = 0.0;
            n = 0;
        }
    }
    env
}

/// Estimate a periodic beatgrid (`bpm`, `first_beat_ms`, `beat_ms`, `confidence`) from a decoded mono
/// slice via 150 Hz kick-band onset flux + comb phase scoring, falling back to `fallback_levels`.
pub fn estimate_beatgrid(
    mono: &[f32],
    sample_rate: u32,
    fallback_levels: &[f32],
    fallback_hz: f32,
    window_offset_ms: u32,
) -> Option<BeatGrid> {
    let kick_env = kick_envelope(mono, sample_rate);
    let (levels, hz) = if kick_env.len() >= 60 {
        let kick_bpm = estimate_bpm_from_envelope(&kick_env, 50.0);
        if kick_bpm.is_some() {
            (kick_env.as_slice(), 50.0)
        } else {
            (fallback_levels, fallback_hz)
        }
    } else {
        (fallback_levels, fallback_hz)
    };
    if levels.len() < 40 || hz <= 0.0 {
        return None;
    }
    let bpm = estimate_bpm_from_envelope(levels, hz)?;
    let beat_ms = 60_000.0 / bpm;
    let period = (hz * 60.0 / bpm).max(2.0);
    let flux: Vec<f32> = levels.windows(2).map(|w| (w[1] - w[0]).max(0.0)).collect();
    if flux.len() < period.ceil() as usize * 2 {
        return None;
    }

    let steps = (period.round() as usize).max(2);
    let mut best_phase = 0usize;
    let mut best_score = 0.0f32;
    let mut sum_score = 0.0f32;
    for phase in 0..steps {
        let mut score = 0.0f32;
        let mut k = 0usize;
        loop {
            let center = (phase as f32 + k as f32 * period).round() as usize;
            if center >= flux.len() {
                break;
            }
            // Allow ±1 frame tolerance around each grid tick to absorb slight live-drummer micro-timing.
            let lo = center.saturating_sub(1);
            let hi = (center + 1).min(flux.len() - 1);
            let peak = flux[lo..=hi].iter().copied().fold(0.0f32, f32::max);
            score += peak;
            k += 1;
        }
        if k > 0 {
            score /= k as f32;
        }
        sum_score += score;
        if score > best_score {
            best_score = score;
            best_phase = phase;
        }
    }

    let mean_score = sum_score / steps as f32;
    if best_score <= 1e-4 || mean_score <= 1e-6 {
        return None;
    }
    let contrast = ((best_score / mean_score) - 1.0).max(0.0);
    let confidence = (contrast * 110.0).round().clamp(0.0, 100.0) as u8;
    if confidence < 18 {
        return None;
    }
    let first_beat_ms = window_offset_ms.saturating_add(((best_phase as f32 / hz) * 1000.0).round() as u32);
    Some(BeatGrid { bpm, first_beat_ms, beat_ms, confidence })
}

/// Inspect a `Tail` ring of RMS levels recorded over `window_secs` seconds.
pub fn analyze_tail_levels(levels: &[f32], window_secs: f32) -> TrackMix {
    if levels.is_empty() || window_secs <= 0.0 {
        return TrackMix { bpm: None, energy: 0.35, beat: None, vocal: 0 };
    }
    let frame_hz = levels.len() as f32 / window_secs;
    let sum_sq: f32 = levels.iter().map(|&v| v * v).sum();
    let energy = (sum_sq / levels.len() as f32).sqrt().clamp(0.0, 1.0);
    let bpm = estimate_bpm_from_envelope(levels, frame_hz);
    TrackMix { bpm, energy, beat: None, vocal: 0 }
}

/// Fast time-domain mid-band (`300–3400 Hz`) vocal density estimate (`0..=255`) without FFT overhead.
fn quick_vocal_density(mono: &[f32], sample_rate: u32) -> u8 {
    if mono.is_empty() || sample_rate < 8000 {
        return 0;
    }
    let dt = 1.0 / sample_rate as f32;
    let hp_rc = 1.0 / (std::f32::consts::TAU * 300.0);
    let lp_rc = 1.0 / (std::f32::consts::TAU * 3400.0);
    let hp_a = hp_rc / (hp_rc + dt);
    let lp_a = dt / (lp_rc + dt);
    let (mut prev_in, mut hp, mut lp, mut tot_sq, mut mid_sq) = (0.0f32, 0.0f32, 0.0f32, 0.0f64, 0.0f64);
    for &s in mono {
        hp = hp_a * (hp + s - prev_in);
        prev_in = s;
        lp += lp_a * (hp - lp);
        tot_sq += f64::from(s * s);
        mid_sq += f64::from(lp * lp);
    }
    if tot_sq <= 1e-8 {
        return 0;
    }
    ((mid_sq / tot_sq).sqrt() * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Pick a Spotify-style smart cue-in point from an RMS intro envelope (`frame_hz`):
/// skips leading silence cleanly, and jumps past long quiet ambient intros (>= 2s)
/// to land just before the first sustained musical entry without chopping immediate starts.
pub fn smart_cue_in_from_envelope(levels: &[f32], frame_hz: f32, max_cue_secs: f32) -> Duration {
    if levels.is_empty() || frame_hz <= 0.0 || max_cue_secs <= 0.0 {
        return Duration::ZERO;
    }
    let max_frames = ((max_cue_secs * frame_hz).floor() as usize).clamp(1, levels.len());
    const SILENCE_RMS: f32 = 0.0063; // ~ -44 dBFS
    let non_silent = levels[..max_frames].iter().position(|&v| v >= SILENCE_RMS).unwrap_or(0);

    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let settled = sorted[sorted.len() * 85 / 100];
    if settled < 0.025 {
        return Duration::from_secs_f32(non_silent as f32 / frame_hz);
    }

    let early_end = (non_silent + (1.6 * frame_hz).round() as usize).min(max_frames);
    let early_peak = levels[non_silent..early_end].iter().copied().fold(0.0f32, f32::max);
    if early_peak >= settled * 0.55 {
        return Duration::from_secs_f32(non_silent as f32 / frame_hz);
    }

    let win = (0.30 * frame_hz).round().max(1.0) as usize;
    let thresh = settled * 0.45;
    let entry = (non_silent..=max_frames.saturating_sub(win)).find(|&i| {
        let sum: f32 = levels[i..i + win].iter().sum();
        sum / win as f32 >= thresh
    });
    let Some(i) = entry else {
        return Duration::from_secs_f32(non_silent as f32 / frame_hz);
    };
    if ((i.saturating_sub(non_silent)) as f32 / frame_hz) < 2.0 {
        return Duration::from_secs_f32(non_silent as f32 / frame_hz);
    }
    let pre_roll = (0.06 * frame_hz).round() as usize;
    let cue_idx = i.saturating_sub(pre_roll).max(non_silent);
    Duration::from_secs_f32(cue_idx as f32 / frame_hz)
}

/// Analyze an already-buffered intro slice (`max_scan` from start) in a single pass
/// to compute a Spotify-style smart cue-in offset and incoming BPM/energy past that cue.
pub fn detect_smart_cue_in(shared: &Arc<Shared>, max_scan: Duration) -> (Duration, Option<TrackMix>) {
    if max_scan < Duration::from_secs(1) {
        return (Duration::ZERO, None);
    }
    let Ok(decoder) = stream::decoder(shared.clone(), false) else {
        return (Duration::ZERO, None);
    };
    let ch = decoder.channels().get().max(1) as usize;
    let sr = decoder.sample_rate().get().max(1) as usize;
    let hop = (sr / 50).max(1) * ch; // 20 ms envelope frames (50 Hz)
    let max_samples = ((max_scan.as_secs_f64() * sr as f64) as usize).saturating_mul(ch);

    let mut frame_levels = Vec::with_capacity(900);
    let mut mono = Vec::with_capacity(max_samples / ch + 16);
    let mut block_sq = 0.0f64;
    let mut block_count = 0usize;
    let mut frame_sum = 0.0f32;
    let mut frame_ch = 0usize;
    for s in decoder.take(max_samples) {
        let f = f64::from(s);
        block_sq += f * f;
        block_count += 1;
        if block_count >= hop {
            frame_levels.push((block_sq / block_count as f64).sqrt() as f32);
            block_sq = 0.0;
            block_count = 0;
        }
        frame_sum += s;
        frame_ch += 1;
        if frame_ch >= ch {
            mono.push(frame_sum / ch as f32);
            frame_sum = 0.0;
            frame_ch = 0;
        }
    }
    if frame_levels.is_empty() {
        return (Duration::ZERO, None);
    }
    let cue = smart_cue_in_from_envelope(&frame_levels, 50.0, max_scan.as_secs_f32());
    let cue_frame = ((cue.as_secs_f32() * 50.0).round() as usize).min(frame_levels.len());
    let tail = if frame_levels.len().saturating_sub(cue_frame) >= 45 {
        &frame_levels[cue_frame..]
    } else {
        &frame_levels[..]
    };
    let beat = estimate_beatgrid(&mono, sr as u32, &frame_levels, 50.0, 0);
    let vocal = quick_vocal_density(&mono, sr as u32);
    let mix = (tail.len() >= 45).then(|| {
        let mut m = analyze_tail_levels(tail, tail.len() as f32 / 50.0);
        m.vocal = vocal;
        if let Some(g) = beat {
            m.bpm = Some(g.bpm);
            m.beat = Some(g);
        }
        m
    });
    (cue, mix)
}

/// Perform full head-slice analysis (BPM, Camelot key, energy, smart cue-in, vocal ratio & waveform peaks)
/// from buffered memory without blocking on network downloads.
pub fn analyze_head_full(shared: &Arc<Shared>, max_scan: Duration) -> Option<TrackAnalysis> {
    if max_scan < Duration::from_secs(3) {
        return None;
    }
    let decoder = stream::decoder(shared.clone(), false).ok()?;
    let ch = decoder.channels().get().max(1) as usize;
    let sr = decoder.sample_rate().get().max(1);
    let sr_usize = sr as usize;
    let hop = (sr_usize / 50).max(1) * ch;
    let max_samples = ((max_scan.as_secs_f64() * f64::from(sr)) as usize).saturating_mul(ch);

    let mut frame_levels = Vec::with_capacity(900);
    let mut mono = Vec::with_capacity(max_samples / ch + 16);
    let mut block_sq = 0.0f64;
    let mut block_count = 0usize;
    let mut frame_sum = 0.0f32;
    let mut frame_ch = 0usize;
    for s in decoder.take(max_samples) {
        let f = f64::from(s);
        block_sq += f * f;
        block_count += 1;
        if block_count >= hop {
            frame_levels.push((block_sq / block_count as f64).sqrt() as f32);
            block_sq = 0.0;
            block_count = 0;
        }
        frame_sum += s;
        frame_ch += 1;
        if frame_ch >= ch {
            mono.push(frame_sum / ch as f32);
            frame_sum = 0.0;
            frame_ch = 0;
        }
    }
    if frame_levels.len() < 45 {
        return None;
    }
    let cue = smart_cue_in_from_envelope(&frame_levels, 50.0, max_scan.as_secs_f32());
    let cue_frame = ((cue.as_secs_f32() * 50.0).round() as usize).min(frame_levels.len());
    let eval = if frame_levels.len().saturating_sub(cue_frame) >= 45 {
        &frame_levels[cue_frame..]
    } else {
        &frame_levels[..]
    };
    let mix = analyze_tail_levels(eval, eval.len() as f32 / 50.0);
    let (key, head_vocal, _) = analyze_mono_spectrum(&mono, sr);
    let head_beat = estimate_beatgrid(&mono, sr, &frame_levels, 50.0, 0);
    Some(TrackAnalysis {
        bpm: head_beat.map(|g| g.bpm).or(mix.bpm),
        key,
        energy: mix.energy,
        cue_in_ms: cue.as_millis() as u32,
        suggested_out_ms: None,
        head_vocal,
        tail_vocal: 0,
        head_peaks: downsample_peaks(&frame_levels, WAVEFORM_BINS),
        tail_peaks: Vec::new(),
        head_beat,
        tail_beat: None,
    })
}

/// Analyze a decoded tail buffer (`mono` at `sample_rate`, `rms` at `tail_hz`) into a `TrackAnalysis`.
pub fn analyze_tail_full(
    rms: &[f32],
    mono: &[f32],
    sample_rate: u32,
    tail_window: Duration,
    scanned_from: Duration,
) -> TrackAnalysis {
    let window_secs = rms.len() as f32 * tail_window.as_secs_f32();
    let mix = analyze_tail_levels(rms, window_secs);
    let tail_hz = if tail_window.as_secs_f32() > 0.0 { 1.0 / tail_window.as_secs_f32() } else { 20.0 };
    let (key, tail_vocal, vocal_ratios) = analyze_mono_spectrum(mono, sample_rate);
    let chunk_secs = ANALYSIS_FFT_N as f32 / sample_rate.max(1) as f32;
    let raw_out = find_low_vocal_tail_ms(&vocal_ratios, chunk_secs, rms, tail_hz, scanned_from);
    let tail_beat = estimate_beatgrid(mono, sample_rate, rms, tail_hz, scanned_from.as_millis() as u32);
    let suggested_out_ms = raw_out.map(|ms| tail_beat.map_or(ms, |g| g.nearest_beat_ms(ms)));
    TrackAnalysis {
        bpm: tail_beat.map(|g| g.bpm).or(mix.bpm),
        key,
        energy: mix.energy,
        cue_in_ms: 0,
        suggested_out_ms,
        head_vocal: 0,
        tail_vocal,
        head_peaks: Vec::new(),
        tail_peaks: downsample_peaks(rms, WAVEFORM_BINS),
        head_beat: None,
        tail_beat,
    }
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

/// Compute a phase-locked cue-in timestamp (`>= base_in_ms`) for the incoming track so its kick
/// beats align with the outgoing track's beat phase at `out_mix_start_ms` within `max_shift_ms`.
pub fn phase_align_offset_ms(
    out_grid: Option<BeatGrid>,
    out_mix_start_ms: u32,
    in_grid: Option<BeatGrid>,
    base_in_ms: u32,
    max_shift_ms: u32,
) -> u32 {
    let (Some(og), Some(ig)) = (out_grid, in_grid) else {
        return base_in_ms;
    };
    if og.beat_ms <= 50.0 || ig.beat_ms <= 50.0 || og.confidence < 18 || ig.confidence < 18 {
        return base_in_ms;
    }
    let out_phase = (f64::from(out_mix_start_ms) - f64::from(og.first_beat_ms)).rem_euclid(f64::from(og.beat_ms));
    let target_in_phase = (out_phase / f64::from(og.beat_ms)) * f64::from(ig.beat_ms);
    let in_phase = (f64::from(base_in_ms) - f64::from(ig.first_beat_ms)).rem_euclid(f64::from(ig.beat_ms));
    let shift = (target_in_phase - in_phase).rem_euclid(f64::from(ig.beat_ms)).round() as u32;
    if shift <= max_shift_ms {
        base_in_ms.saturating_add(shift)
    } else {
        base_in_ms
    }
}

/// Choose an automatic DJ transition style, 3-band EQ trims, and vocal-ducking flag for an AutoMix pair.
pub fn auto_pair_recipe(
    out_vocal: u8,
    in_vocal: u8,
    out_bpm: Option<f32>,
    in_bpm: Option<f32>,
    out_energy: f32,
    in_energy: f32,
) -> (CrossfadeStyle, super::EqTrim, super::EqTrim, bool) {
    let vocal_duck = out_vocal >= 115 && in_vocal >= 115;
    let out_eq = if vocal_duck {
        super::EqTrim { low: 100, mid: 100, high: 94 }
    } else {
        super::EqTrim::default()
    };
    let in_eq = if out_energy >= 0.48 && in_energy >= 0.48 {
        super::EqTrim { low: 82, mid: 100, high: 100 }
    } else {
        super::EqTrim::default()
    };
    let style = if in_energy > out_energy + 0.16 && (out_bpm.zip(in_bpm).is_none_or(|(a, b)| (b / a - 1.0).abs() <= 0.08)) {
        CrossfadeStyle::Rise
    } else {
        CrossfadeStyle::AutoMix
    };
    (style, out_eq, in_eq, vocal_duck)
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

/// Heuristic energy + groove signature when PCM isn't decoded yet, preferring cached real analysis.
fn mix_signature(track: &Track, cache: &HashMap<String, TrackAnalysis>) -> (f32, Option<CamelotKey>, f32) {
    let cached = cache.get(&track.id);
    let dur = track.duration.unwrap_or(210) as f32;
    let fallback_bpm = match dur {
        d if d < 165.0 => 126.0,
        d if d < 220.0 => 118.0,
        d if d < 280.0 => 108.0,
        _ => 98.0,
    };
    let hash = track.id.bytes().fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(u32::from(b)));
    let fallback_energy = 0.28 + ((hash % 45) as f32) / 100.0;
    let bpm = cached.and_then(|c| c.bpm).unwrap_or(fallback_bpm);
    let key = cached.and_then(|c| c.key);
    let energy = cached.map(|c| c.energy).filter(|&e| e > 0.0).unwrap_or(fallback_energy);
    (bpm, key, energy)
}

/// Pairwise DJ Transition Quality Check between two tracks (BPM %, Camelot Key, vocal density, phrase overlap).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransitionCheck {
    pub bpm_a: Option<f32>,
    pub bpm_b: Option<f32>,
    /// Minimal tempo difference percentage after accounting for half/double-time octaves.
    pub bpm_diff_pct: Option<f32>,
    pub key_a: Option<CamelotKey>,
    pub key_b: Option<CamelotKey>,
    /// Harmonic Camelot compatibility `0..=100`.
    pub key_compat: Option<u8>,
    /// Outgoing tail & incoming head both contain dense mid-band vocals.
    pub vocal_clash: bool,
    /// Phrase-aligned suggested crossfade duration in ms.
    pub ideal_ms: u32,
    /// Overall transition quality score (`0..=100`).
    pub score: u8,
}

/// Evaluate how naturally track `from` flows into `to` based on cached BPM, Camelot key & vocal density.
pub fn evaluate_transition(from: Option<&TrackAnalysis>, to: Option<&TrackAnalysis>) -> TransitionCheck {
    let bpm_a = from.and_then(|a| a.bpm);
    let bpm_b = to.and_then(|b| b.bpm);
    let key_a = from.and_then(|a| a.key);
    let key_b = to.and_then(|b| b.key);

    let bpm_diff_pct = match (bpm_a, bpm_b) {
        (Some(a), Some(b)) if a > 10.0 && b > 10.0 => {
            let candidates = [b / a, b / (a * 2.0), (b * 2.0) / a];
            let pct = candidates
                .into_iter()
                .map(|r| (r - 1.0).abs() * 100.0)
                .fold(f32::INFINITY, f32::min);
            Some(pct)
        }
        _ => None,
    };
    let key_compat = key_a.zip(key_b).map(|(a, b)| a.compatibility(b));
    let vocal_clash = from.zip(to).is_some_and(|(a, b)| a.tail_vocal >= 135 && b.head_vocal >= 135);
    let ideal_ms = phrase_crossfade_ms(6000, bpm_a, bpm_b);

    let mut score = 82.0f32;
    if let Some(pct) = bpm_diff_pct {
        score = if pct <= 1.5 {
            score + 12.0
        } else if pct <= 4.5 {
            score + 4.0 - pct
        } else {
            score - (pct - 4.0).min(38.0) * 1.4
        };
    }
    if let Some(k) = key_compat {
        score = score * 0.55 + f32::from(k) * 0.45;
    }
    if vocal_clash {
        score -= 14.0;
    }

    TransitionCheck {
        bpm_a,
        bpm_b,
        bpm_diff_pct,
        key_a,
        key_b,
        key_compat,
        vocal_clash,
        ideal_ms,
        score: score.round().clamp(0.0, 100.0) as u8,
    }
}

fn transition_step_cost(
    cur_sig: (f32, Option<CamelotKey>, f32),
    cur_artist: &str,
    cand_sig: (f32, Option<CamelotKey>, f32),
    cand_artist: &str,
    target_energy: f32,
) -> f32 {
    let (cur_bpm, cur_key, cur_energy) = cur_sig;
    let (bpm, key, energy) = cand_sig;
    let ratio = tempo_match_ratio(Some(cur_bpm), Some(bpm));
    let bpm_diff = if (ratio - 1.0).abs() > 1e-4 {
        (ratio - 1.0).abs() * 12.0
    } else {
        ((cur_bpm - bpm).abs() / 55.0).min(1.6)
    };
    let key_penalty = match (cur_key, key) {
        (Some(a), Some(b)) => f32::from(100u8.saturating_sub(a.compatibility(b))) / 35.0,
        _ => 0.0,
    };
    let energy_step = (cur_energy - energy).abs() * 2.0 + (energy - target_energy).abs() * 0.6;
    let artist_penalty = if !cur_artist.is_empty() && cand_artist == cur_artist { 1.4 } else { 0.0 };
    bpm_diff + key_penalty + energy_step + artist_penalty
}

fn primary_artist(t: &Track) -> String {
    t.artists.first().map(|a| a.name.trim().to_ascii_lowercase()).unwrap_or_default()
}

/// Reorder playlist tracks for an AutoMix / Smart Reorder DJ set using cached BPM, Camelot Key & energy:
/// avoids clustering same artists back-to-back while prioritizing harmonic & tempo compatibility.
pub fn order_tracks_smart(tracks: &[Track], cache: &HashMap<String, TrackAnalysis>) -> Vec<Track> {
    if tracks.len() <= 2 {
        return tracks.to_vec();
    }
    let mut remaining: Vec<usize> = (0..tracks.len()).collect();
    let sigs: Vec<_> = tracks.iter().map(|t| mix_signature(t, cache)).collect();
    let artists: Vec<String> = tracks.iter().map(primary_artist).collect();

    // Start near moderate energy (0.45) while favoring artists with multiple tracks so they interleave cleanly.
    let mut artist_counts: HashMap<&str, usize> = HashMap::new();
    for a in &artists {
        if !a.is_empty() {
            *artist_counts.entry(a.as_str()).or_insert(0) += 1;
        }
    }
    let first_pos = remaining
        .iter()
        .enumerate()
        .min_by(|&(_, &a), &(_, &b)| {
            let ca = (sigs[a].2 - 0.45).abs() - (artist_counts.get(artists[a].as_str()).copied().unwrap_or(1).saturating_sub(1)) as f32 * 0.6;
            let cb = (sigs[b].2 - 0.45).abs() - (artist_counts.get(artists[b].as_str()).copied().unwrap_or(1).saturating_sub(1)) as f32 * 0.6;
            ca.total_cmp(&cb)
        })
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(tracks.len());
    let mut cur_sig = sigs[remaining[first_pos]];
    let cur_artist_buf = artists[remaining[first_pos]].clone();
    let mut cur_artist = cur_artist_buf;
    out.push(tracks[remaining.remove(first_pos)].clone());

    while !remaining.is_empty() {
        let progress = out.len() as f32 / tracks.len() as f32;
        let target_energy = 0.35 + 0.30 * (progress * std::f32::consts::PI).sin();
        let next_pos = remaining
            .iter()
            .enumerate()
            .min_by(|&(_, &a), &(_, &b)| {
                let ca = transition_step_cost(cur_sig, &cur_artist, sigs[a], &artists[a], target_energy);
                let cb = transition_step_cost(cur_sig, &cur_artist, sigs[b], &artists[b], target_energy);
                ca.total_cmp(&cb)
            })
            .map(|(pos, _)| pos)
            .unwrap_or(0);

        let chosen = remaining.remove(next_pos);
        cur_sig = sigs[chosen];
        cur_artist = artists[chosen].clone();
        out.push(tracks[chosen].clone());
    }
    out
}

/// Reorder upcoming queue tracks starting seamlessly from an already-playing `anchor` track.
pub fn order_upcoming_tracks(anchor: Option<&Track>, upcoming: &[Track], cache: &HashMap<String, TrackAnalysis>) -> Vec<Track> {
    if upcoming.len() <= 1 {
        return upcoming.to_vec();
    }
    let Some(first_anchor) = anchor else {
        return order_tracks_smart(upcoming, cache);
    };
    let mut remaining: Vec<usize> = (0..upcoming.len()).collect();
    let sigs: Vec<_> = upcoming.iter().map(|t| mix_signature(t, cache)).collect();
    let artists: Vec<String> = upcoming.iter().map(primary_artist).collect();

    let mut cur_sig = mix_signature(first_anchor, cache);
    let mut cur_artist = primary_artist(first_anchor);
    let mut out = Vec::with_capacity(upcoming.len());

    while !remaining.is_empty() {
        let progress = (out.len() + 1) as f32 / (upcoming.len() + 1) as f32;
        let target_energy = 0.35 + 0.30 * (progress * std::f32::consts::PI).sin();
        let next_pos = remaining
            .iter()
            .enumerate()
            .min_by(|&(_, &a), &(_, &b)| {
                let ca = transition_step_cost(cur_sig, &cur_artist, sigs[a], &artists[a], target_energy);
                let cb = transition_step_cost(cur_sig, &cur_artist, sigs[b], &artists[b], target_energy);
                ca.total_cmp(&cb)
            })
            .map(|(pos, _)| pos)
            .unwrap_or(0);

        let chosen = remaining.remove(next_pos);
        cur_sig = sigs[chosen];
        cur_artist = artists[chosen].clone();
        out.push(upcoming[chosen].clone());
    }
    out
}

/// Reorder playlist tracks for an AutoMix DJ set without external cache context.
#[cfg_attr(not(test), allow(dead_code))]
pub fn order_playlist_for_mix(tracks: &[Track]) -> Vec<Track> {
    order_tracks_smart(tracks, &HashMap::new())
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

    #[test]
    fn smart_cue_in_jumps_past_ambient_intro_and_keeps_tight_starts() {
        // 0.5s near-silence + 9.5s soft pad + strong beat entry at 10.0s -> jumps right before 10.0s.
        let mut ambient = Vec::with_capacity(900);
        ambient.extend(std::iter::repeat_n(0.001, 25));
        ambient.extend(std::iter::repeat_n(0.06, 475));
        ambient.extend(std::iter::repeat_n(0.50, 400));
        let cue = smart_cue_in_from_envelope(&ambient, 50.0, 14.0).as_secs_f32();
        assert!((9.6..=10.1).contains(&cue), "expected cue near 10s drop, got {cue}");

        // Tight pop start after 0.2s silence -> only skips silence, keeps the opening beat.
        let mut tight = Vec::with_capacity(500);
        tight.extend(std::iter::repeat_n(0.001, 10));
        tight.extend(std::iter::repeat_n(0.55, 490));
        let tight_cue = smart_cue_in_from_envelope(&tight, 50.0, 14.0).as_secs_f32();
        assert!((0.15..=0.35).contains(&tight_cue), "expected tight start ~0.2s, got {tight_cue}");

        // Uniformly gentle ambient ballad -> stays near start without jumping mid-song.
        let gentle = vec![0.015; 500];
        assert!(smart_cue_in_from_envelope(&gentle, 50.0, 14.0) < Duration::from_secs(1));
    }

    #[test]
    fn manual_mix_round_trips_and_clamps_values() {
        let raw = ManualMix {
            mix_out_ms: Some(185_000),
            mix_in_ms: 10_500,
            duration_ms: 400,
            style: CrossfadeStyle::FilterSweep,
            out_eq: EqTrim { low: 80, mid: 180, high: 95 },
            in_eq: EqTrim { low: 110, mid: 100, high: 120 },
            vocal_duck: false,
        };
        let clamped = raw.clamped();
        assert_eq!(clamped.duration_ms, 1000);
        assert_eq!(clamped.mix_out_ms, Some(185_000));
        assert_eq!(clamped.out_eq.mid, 150);
        assert!(!clamped.vocal_duck);
        let spec = raw.to_spec();
        assert_eq!(spec.duration_ms, 1000);
        assert_eq!(spec.mix_in_ms, 10_500);
        assert_eq!(spec.style, Some(CrossfadeStyle::FilterSweep));
        assert_eq!(spec.out_eq, EqTrim { low: 80, mid: 150, high: 95 });
        assert_eq!(spec.in_eq, EqTrim { low: 110, mid: 100, high: 120 });
        assert!(!spec.vocal_duck);

        let json = serde_json::to_string(&clamped).unwrap();
        let back: ManualMix = serde_json::from_str(&json).unwrap();
        assert_eq!(back, clamped);

        // Legacy persisted JSON without Stage 3 EQ / vocal_duck fields loads with sensible defaults.
        let legacy_json = r#"{"mix_out_ms":180000,"mix_in_ms":8000,"duration_ms":6000,"style":"bass-swap"}"#;
        let legacy: ManualMix = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.out_eq, EqTrim::default());
        assert_eq!(legacy.in_eq, EqTrim::default());
        assert!(legacy.vocal_duck);

        assert_eq!(pair_key("idA", "idB"), "idA->idB");
    }

    #[test]
    fn camelot_wheel_maps_keys_and_scores_compatibility() {
        let a_min = CamelotKey::from_pitch_class(9, true);
        let c_maj = CamelotKey::from_pitch_class(0, false);
        let e_min = CamelotKey::from_pitch_class(4, true);
        let d_min = CamelotKey::from_pitch_class(2, true);
        let cs_min = CamelotKey::from_pitch_class(1, true);
        let gs_min = CamelotKey::from_pitch_class(8, true);
        let f_maj = CamelotKey::from_pitch_class(5, false);

        assert_eq!(a_min.code(), "8A");
        assert_eq!(a_min.name(), "Am");
        assert_eq!(c_maj.code(), "8B");
        assert_eq!(c_maj.name(), "C");
        assert_eq!(e_min.code(), "9A");
        assert_eq!(d_min.code(), "7A");
        assert_eq!(cs_min.code(), "12A");
        assert_eq!(gs_min.code(), "1A");
        assert_eq!(f_maj.code(), "7B");

        assert_eq!(a_min.compatibility(a_min), 100);
        assert_eq!(a_min.compatibility(e_min), 90);
        assert_eq!(a_min.compatibility(c_maj), 88);
        assert_eq!(cs_min.compatibility(gs_min), 90);
        assert_eq!(a_min.compatibility(CamelotKey::from_pitch_class(6, false)), 25);
    }

    #[test]
    fn analyze_mono_spectrum_detects_key_and_vocal_band() {
        // Synthesize A minor triad (A3=220Hz, C4=261.63Hz, E4=329.63Hz, A4=440Hz, E5=659.25Hz)
        let sr = 16_000u32;
        let freqs = [220.0f32, 261.63, 329.63, 440.0, 659.25];
        let mono: Vec<f32> = (0..32_768)
            .map(|n| {
                let t = n as f32 / sr as f32;
                freqs.iter().map(|&f| (std::f32::consts::TAU * f * t).sin() * 0.15).sum()
            })
            .collect();
        let (key, vocal, ratios) = analyze_mono_spectrum(&mono, sr);
        let k = key.expect("A minor key detected");
        assert!(k == CamelotKey { number: 8, minor: true } || k == CamelotKey { number: 8, minor: false }, "got {k:?}");
        assert!(vocal > 80 && !ratios.is_empty());
    }

    #[test]
    fn downsample_peaks_and_track_analysis_merge_work_cleanly() {
        let env = vec![0.1, 0.2, 0.8, 0.4, 0.5, 1.0, 0.2, 0.1];
        let peaks = downsample_peaks(&env, 4);
        assert_eq!(peaks.len(), 4);
        assert_eq!(peaks[2], 255);
        assert!(peaks[0] < peaks[1]);

        let mut base = TrackAnalysis::default();
        let head = TrackAnalysis {
            bpm: Some(124.0),
            key: Some(CamelotKey { number: 8, minor: true }),
            energy: 0.4,
            cue_in_ms: 9500,
            head_vocal: 120,
            head_peaks: vec![10, 200, 255],
            ..Default::default()
        };
        let tail = TrackAnalysis {
            bpm: Some(124.0),
            key: Some(CamelotKey { number: 8, minor: true }),
            energy: 0.6,
            suggested_out_ms: Some(180_000),
            tail_vocal: 70,
            tail_peaks: vec![220, 140, 30],
            ..Default::default()
        };
        base.merge_from(head, true);
        base.merge_from(tail, false);
        assert_eq!(base.bpm, Some(124.0));
        assert_eq!(base.cue_in_ms, 9500);
        assert_eq!(base.suggested_out_ms, Some(180_000));
        assert!((base.energy - 0.5).abs() < 1e-4);
        assert_eq!(base.head_peaks, vec![10, 200, 255]);
        assert_eq!(base.tail_peaks, vec![220, 140, 30]);
    }

    #[test]
    fn smart_reorder_prefers_harmonic_camelot_and_matching_bpm() {
        let anchor = test_track("t0", "DJ A", 200);
        let t_good = test_track("t_good", "DJ B", 205);
        let t_clash = test_track("t_clash", "DJ C", 205);
        let mut cache = HashMap::new();
        cache.insert(
            "t0".into(),
            TrackAnalysis { bpm: Some(124.0), key: Some(CamelotKey { number: 8, minor: true }), energy: 0.50, ..Default::default() },
        );
        cache.insert(
            "t_good".into(),
            TrackAnalysis { bpm: Some(125.0), key: Some(CamelotKey { number: 9, minor: true }), energy: 0.52, ..Default::default() },
        );
        cache.insert(
            "t_clash".into(),
            TrackAnalysis { bpm: Some(92.0), key: Some(CamelotKey { number: 2, minor: false }), energy: 0.52, ..Default::default() },
        );

        let ordered = order_upcoming_tracks(Some(&anchor), &[t_clash, t_good], &cache);
        assert_eq!(ordered[0].id, "t_good");
        assert_eq!(ordered[1].id, "t_clash");
    }

    #[test]
    fn transition_check_computes_bpm_delta_camelot_and_vocal_clash() {
        let a = TrackAnalysis {
            bpm: Some(120.0),
            key: Some(CamelotKey { number: 8, minor: true }),
            tail_vocal: 150,
            ..Default::default()
        };
        let b = TrackAnalysis {
            bpm: Some(124.0),
            key: Some(CamelotKey { number: 9, minor: true }),
            head_vocal: 160,
            ..Default::default()
        };
        let check = evaluate_transition(Some(&a), Some(&b));
        assert!((check.bpm_diff_pct.unwrap() - 3.3333).abs() < 0.05);
        assert_eq!(check.key_compat, Some(90));
        assert!(check.vocal_clash);
        assert_eq!(check.ideal_ms, 5902);
        assert!(check.score < 85 && check.score > 50);
    }

    #[test]
    fn badge_and_beat_grid_format_correctly() {
        let mut a = TrackAnalysis::default();
        assert_eq!(a.badge(), None);
        a.bpm = Some(128.0);
        assert_eq!(a.badge().as_deref(), Some("128 BPM"));
        a.key = Some(CamelotKey { number: 8, minor: true });
        assert_eq!(a.badge().as_deref(), Some("128 BPM · 8A"));

        // At 120 BPM (4/4), 1 bar = 2.0s; across a 16s window, bars 1..=7 sit at i/8 with bar 4 = phrase.
        let grid = beat_grid_positions(Some(120.0), 16.0);
        assert_eq!(grid.len(), 7);
        assert!((grid[0].0 - 0.125).abs() < 1e-4 && !grid[0].1);
        assert!((grid[3].0 - 0.5).abs() < 1e-4 && grid[3].1);
        assert!(beat_grid_positions(None, 16.0).is_empty());
    }

    #[test]
    fn kick_beatgrid_locks_onto_120_bpm_kick_phase_and_rejects_flat_ambient() {
        let sr = 8000u32;
        let len_s = 12usize;
        let offset_ms = 160usize;
        let beat_ms = 500usize; // 120 BPM
        let mut mono = vec![0.0f32; sr as usize * len_s];
        for (i, sample) in mono.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            // Mid/high pad overlay (1 kHz) that would mask broad RMS if not filtered out.
            let pad = 0.08 * (std::f32::consts::TAU * 1000.0 * t).sin();
            let ms = (i * 1000) / sr as usize;
            let kick = if ms >= offset_ms && (ms - offset_ms) % beat_ms < 70 {
                let dt = ((ms - offset_ms) % beat_ms) as f32 / 1000.0;
                0.75 * (-dt * 38.0).exp() * (std::f32::consts::TAU * 75.0 * dt).sin()
            } else {
                0.0
            };
            *sample = pad + kick;
        }

        let grid = estimate_beatgrid(&mono, sr, &[], 50.0, 0).expect("kick grid detected");
        assert!((grid.bpm - 120.0).abs() <= 4.0, "expected ~120 BPM, got {}", grid.bpm);
        assert!(grid.confidence >= 18);
        let phase_err = ((grid.first_beat_ms as i32 - offset_ms as i32).rem_euclid(beat_ms as i32))
            .min(beat_ms as i32 - ((grid.first_beat_ms as i32 - offset_ms as i32).rem_euclid(beat_ms as i32)));
        assert!(phase_err <= 45, "expected beat phase near 160ms, got {}ms", grid.first_beat_ms);
        assert_eq!(grid.nearest_beat_ms(grid.first_beat_ms + 1010), grid.first_beat_ms + (2.0 * grid.beat_ms).round() as u32);

        // Steady ambient pad without kick pulses -> None (no hallucinated beatgrid).
        let ambient: Vec<f32> = (0..sr as usize * 8)
            .map(|i| 0.15 * (std::f32::consts::TAU * 220.0 * i as f32 / sr as f32).sin())
            .collect();
        assert_eq!(estimate_beatgrid(&ambient, sr, &[], 50.0, 0), None);
    }

    #[test]
    fn smart_cue_in_detects_deep_drop_at_16s_within_30s_window() {
        let mut env = Vec::with_capacity(1500);
        env.extend(std::iter::repeat_n(0.06, 800)); // 16.0s soft intro
        env.extend(std::iter::repeat_n(0.55, 700)); // 14.0s main drop
        let cue = smart_cue_in_from_envelope(&env, 50.0, 30.0).as_secs_f32();
        assert!((15.6..=16.1).contains(&cue), "expected cue near 16s drop, got {cue}");
    }

    #[test]
    fn phase_align_offset_locks_kick_beats_to_exact_millisecond() {
        let og = BeatGrid { bpm: 120.0, first_beat_ms: 0, beat_ms: 500.0, confidence: 80 };
        let ig = BeatGrid { bpm: 120.0, first_beat_ms: 50, beat_ms: 500.0, confidence: 80 };
        // Track A starts mixing at 180_200 ms (200ms after beat). Track B's first kick is at 50ms.
        // Entering at 250ms puts Track B 200ms after its 50ms beat -> next beats hit at +300ms simultaneously!
        assert_eq!(phase_align_offset_ms(Some(og), 180_200, Some(ig), 0, 1200), 250);
        // When shift exceeds max_shift_ms, leaves base_in_ms untouched.
        assert_eq!(phase_align_offset_ms(Some(og), 180_200, Some(ig), 0, 100), 0);
        // Missing grid falls back cleanly.
        assert_eq!(phase_align_offset_ms(None, 180_200, Some(ig), 300, 1200), 300);
    }

    #[test]
    fn auto_pair_recipe_selects_rise_drop_cut_and_vocal_duck_cleanly() {
        let (rise_style, _, _, duck) = auto_pair_recipe(150, 140, Some(122.0), Some(123.0), 0.35, 0.65);
        assert_eq!(rise_style, CrossfadeStyle::Rise);
        assert!(duck);

        let (drop_style, _, _, no_duck) = auto_pair_recipe(60, 80, Some(126.0), Some(128.0), 0.32, 0.38);
        assert_eq!(drop_style, CrossfadeStyle::AutoMix);
        assert!(!no_duck);

        let (_, _, bass_trim, _) = auto_pair_recipe(120, 120, Some(120.0), Some(120.0), 0.55, 0.60);
        assert_eq!(bass_trim.low, 82);
    }
}
