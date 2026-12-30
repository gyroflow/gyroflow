// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2026 Adrian <adrian.eddy at gmail>

//! Vendor-neutral lens breathing table builder (e.g. from Gyroflow protobuf `lens_breathing` and
//! `in_camera_breathing_scale`).
//!
//! Produces the same [`BreathingFrame`] representation as `sony::breathing::compute`, so the focal
//! length curves, camera matrix scaling, per-row shader magnification, zooming, and UI toggle work
//! identically across every source.
//!
//! - Single-entry frames (`TagId::FocusBreathingScale`) stay uniform across the frame — neighboring
//!   frames are never interpolated to synthesize unrequested intra-frame rolling-shutter breathing.
//! - Multi-sample frames (`TagId::FocusBreathingSamples`, instantaneous `focal_scale` values timed
//!   on the camera clock in µs relative to the frame's first-read row readout) are assembled into
//!   contiguous camera-clock timelines per recording part and integrated piecewise-linearly over
//!   each row's exposure window `[t_read(row) - exposure, t_read(row)]` (or evaluated at `t_read`
//!   when exposure is zero/absent), respecting `frame_readout_direction` and `FrameMapping`.

use std::ops::Range;
use rayon::iter::{ IntoParallelRefIterator, ParallelIterator };
use telemetry_parser::tags_impl::{ GetWithType, GroupId, TagId, TimeScalar };
use telemetry_parser::util::SampleInfo;

use crate::gyro_source::{ BreathingFrame, FrameMapping };
use crate::gyro_source::per_frame::PerFrame;
use crate::gyro_source::sony::breathing::compact_table;
use crate::stabilization_params::ReadoutDirection;

const WHAT: &str = "Lens breathing";
const ROWS: usize = 513;
/// Samples closer than this (µs) collapse to one (guard samples repeated across adjacent frames
/// can differ by rounding).
const SAME_SAMPLE_US: f64 = 2.0;
/// A forward jump larger than this (µs), or any backward step on the camera clock, starts a new
/// contiguous timeline run (matching `sony::PICTURE_RUN_GAP_US`).
const RUN_GAP_US: f64 = 10_000_000.0;

#[derive(Clone)]
struct RawBreathing {
    /// Uniform optical focal_scale when the frame carried a single entry.
    scalar: Option<f32>,
    /// Instantaneous camera-clock samples `(t_abs_us, focal_scale)` when the frame carried multiple
    /// timed entries.
    samples: Vec<(f64, f64)>,
    /// Optional in-camera breathing compensation scale (`A`, where `B * A == 1` for full compensation).
    applied: Option<f32>,
    /// Camera-clock readout instant of the frame's first-read row (µs).
    start_us: f64,
    /// Frame readout duration (µs), 0 when global shutter / unknown.
    readout_us: f64,
    /// Exposure duration (µs), 0 when unknown.
    exposure_us: f64,
    /// Fraction of the frame's readout spanned by the video picture (`FrameMapping::readout_extent`).
    readout_extent: f64,
    /// Shift of the video picture's midpoint along the readout (`FrameMapping::centre_shift`).
    centre_shift: f64,
    /// Mapped capture origin and extent along the readout axis (Y/H for vertical, X/W for horizontal).
    crop_origin: f32,
    crop_extent: f32,
}

/// Piecewise-linear instantaneous breathing timeline `B(t)` over one contiguous camera-clock run.
/// Clamped flat outside `[times[0], times[last]]`.
struct BreathingTimeline {
    times: Vec<f64>,
    values: Vec<f64>,
}

impl BreathingTimeline {
    fn new(mut pts: Vec<(f64, f64)>) -> Self {
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        pts.dedup_by(|later, kept| later.0 - kept.0 < SAME_SAMPLE_US);
        let (times, values) = pts.into_iter().unzip();
        Self { times, values }
    }

    fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// Piecewise-linear evaluation of `B(t)`, clamped flat outside the sample range.
    fn at(&self, t: f64) -> f64 {
        let n = self.times.len();
        if n == 0 { return 1.0; }
        if n == 1 || t <= self.times[0] { return self.values[0]; }
        if t >= self.times[n - 1] { return self.values[n - 1]; }
        let k = self.times.partition_point(|x| *x <= t).saturating_sub(1).min(n - 2);
        let h = self.times[k + 1] - self.times[k];
        if !(h > 0.0) { return self.values[k]; }
        let u = ((t - self.times[k]) / h).clamp(0.0, 1.0);
        self.values[k] * (1.0 - u) + self.values[k + 1] * u
    }

    /// Exact average `(1 / (b - a)) * ∫_a^b B(t) dt` over the piecewise-linear curve.
    /// Integrates directly over the segments overlapping `[a, b]` to avoid catastrophic cancellation
    /// on large camera-clock timestamps. Always stays within `[min(values), max(values)]`.
    fn average(&self, a: f64, b: f64) -> f64 {
        let n = self.times.len();
        if n == 0 { return 1.0; }
        if n == 1 || !(b > a) { return self.at(b); }
        let span = b - a;
        let mut acc = 0.0;
        let mut cur = a;

        if cur < self.times[0] {
            let end = b.min(self.times[0]);
            acc += self.values[0] * (end - cur);
            cur = end;
        }

        if cur < b && cur < self.times[n - 1] {
            let mut k = self.times.partition_point(|x| *x <= cur).saturating_sub(1).min(n - 2);
            while cur < b && k < n - 1 {
                let t1 = self.times[k + 1];
                let end = b.min(t1);
                if end > cur {
                    let v0 = self.at_in_segment(k, cur);
                    let v1 = self.at_in_segment(k, end);
                    acc += 0.5 * (v0 + v1) * (end - cur);
                    cur = end;
                }
                k += 1;
            }
        }

        if cur < b {
            acc += self.values[n - 1] * (b - cur);
        }

        acc / span
    }

    #[inline]
    fn at_in_segment(&self, k: usize, t: f64) -> f64 {
        let h = self.times[k + 1] - self.times[k];
        if !(h > 0.0) { return self.values[k]; }
        let u = ((t - self.times[k]) / h).clamp(0.0, 1.0);
        self.values[k] * (1.0 - u) + self.values[k + 1] * u
    }
}

fn eval_multi_frame(
    raw: &RawBreathing,
    timeline: &BreathingTimeline,
    readout_direction: ReadoutDirection,
) -> Option<BreathingFrame> {
    if timeline.is_empty() { return None; }
    let eval_at = |t_read: f64| -> f32 {
        let val = if raw.exposure_us > 0.0 {
            timeline.average(t_read - raw.exposure_us, t_read)
        } else {
            timeline.at(t_read)
        };
        val as f32
    };

    let focal = if !(raw.readout_us > 0.0) {
        vec![eval_at(raw.start_us)]
    } else {
        let u_start = 0.5 + raw.centre_shift - raw.readout_extent / 2.0;
        let u_end   = 0.5 + raw.centre_shift + raw.readout_extent / 2.0;
        let inverted = readout_direction.is_inverted();
        let table: Vec<f32> = (0..ROWS).map(|r| {
            let v = r as f64 / (ROWS - 1) as f64;
            let u = if inverted { 1.0 - v } else { v };
            let u_frame = u_start + u * (u_end - u_start);
            eval_at(raw.start_us + u_frame * raw.readout_us)
        }).collect();
        compact_table(&table)
    };

    if focal.is_empty() || focal.iter().any(|k| !(k.is_finite() && *k > 0.0)) {
        return None;
    }

    Some(BreathingFrame {
        focal,
        applied: raw.applied,
        crop_y: raw.crop_origin,
        crop_h: raw.crop_extent,
    })
}

/// Computes per-frame [`BreathingFrame`] entries from vendor-neutral `GroupId::LensBreathing` tags
/// (`TagId::FocusBreathingScale`, `TagId::FocusBreathingSamples`, `TagId::InCameraBreathingScale`).
///
/// Returns an empty vector when no sample carries these tags (e.g. native Sony, Canon, SIGMA fp, or
/// protobuf streams without breathing data).
pub(super) fn compute(
    samples: &[SampleInfo],
    frames: &[Option<usize>],
    parts: &[Range<usize>],
    size: (usize, usize),
    readout_direction: ReadoutDirection,
    clip_readout_ms: Option<f64>,
) -> Vec<BreathingFrame> {
    let horizontal = readout_direction.is_horizontal();
    let default_extent = if horizontal { size.0.max(1) as f32 } else { size.1.max(1) as f32 };
    let clip_readout_us = clip_readout_ms.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0) * 1000.0;

    let mut by_frame = PerFrame::<RawBreathing>::new(WHAT);
    let mut has_any = false;

    for (info, &frame) in samples.iter().zip(frames) {
        let (Some(frame), Some(tag_map)) = (frame, info.tag_map.as_ref()) else { continue };
        let Some(lb) = tag_map.get(&GroupId::LensBreathing) else { continue };

        let scalar = (lb.get_t(TagId::FocusBreathingScale) as Option<&f32>)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0);

        let imager = tag_map.get(&GroupId::Imager);
        let first_frame_ts_ms = imager
            .and_then(|im| im.get_t(TagId::FirstFrameTimestamp) as Option<&f64>)
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let start_us = (info.timestamp_ms + first_frame_ts_ms) * 1000.0;

        let multi: Vec<(f64, f64)> = (lb.get_t(TagId::FocusBreathingSamples) as Option<&Vec<TimeScalar<f64>>>)
            .map(|arr| {
                arr.iter()
                    .filter(|s| s.t.is_finite() && s.v.is_finite() && s.v > 0.0)
                    .map(|s| (start_us + s.t, s.v))
                    .collect()
            })
            .unwrap_or_default();

        if scalar.is_none() && multi.is_empty() {
            continue;
        }

        let applied = (lb.get_t(TagId::InCameraBreathingScale) as Option<&f32>)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0);

        let exposure_us = imager
            .and_then(|im| im.get_t(TagId::ExposureTime) as Option<&f64>)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0) * 1000.0;
        let readout_us = imager
            .and_then(|im| im.get_t(TagId::FrameReadoutTime) as Option<&f64>)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|ms| ms * 1000.0)
            .unwrap_or(clip_readout_us);

        let mapping = FrameMapping::of(tag_map, size);
        let capture_origin = imager
            .and_then(|im| im.get_t(TagId::CaptureAreaOrigin) as Option<&(f32, f32)>)
            .copied()
            .unwrap_or((0.0, 0.0));
        let (crop_origin, crop_extent) = match imager.and_then(|im| im.get_t(TagId::CaptureAreaSize) as Option<&(f32, f32)>).copied() {
            Some(area) if area.0 > 0.0 && area.1 > 0.0 => {
                let (origin, mapped) = mapping.capture_area(capture_origin, area);
                if horizontal { (origin.0, mapped.0) } else { (origin.1, mapped.1) }
            }
            _ => (0.0, default_extent),
        };
        let (crop_origin, crop_extent) = if crop_extent.is_finite() && crop_extent > 0.0 && crop_origin.is_finite() {
            (crop_origin, crop_extent)
        } else {
            (0.0, default_extent)
        };

        has_any = true;
        by_frame.set(frame, RawBreathing {
            scalar,
            samples: multi,
            applied,
            start_us,
            readout_us,
            exposure_us,
            readout_extent: mapping.readout_extent(readout_direction),
            centre_shift: mapping.centre_shift(readout_direction),
            crop_origin,
            crop_extent,
        });
    }

    if !has_any {
        return Vec::new();
    }

    by_frame.report();
    let raw_frames = by_frame.into_options();
    if raw_frames.is_empty() {
        return Vec::new();
    }

    let part_ranges: Vec<Range<usize>> = if parts.len() > 1 {
        parts.iter().enumerate().map(|(i, p)| {
            let start = p.start.min(raw_frames.len());
            let end = if i + 1 == parts.len() {
                raw_frames.len()
            } else {
                p.end.min(raw_frames.len())
            };
            start..end
        }).collect()
    } else {
        vec![0..raw_frames.len()]
    };

    let mut resolved = PerFrame::<BreathingFrame>::new(WHAT);

    for part in part_ranges {
        // Collect indices of multi-sample frames in this part, split into contiguous camera-clock runs.
        let mut multi_frames: Vec<usize> = Vec::new();
        for f in part.clone() {
            let Some(raw) = raw_frames[f].as_ref() else { continue };
            if !raw.samples.is_empty() {
                multi_frames.push(f);
            } else if let Some(s) = raw.scalar {
                resolved.set(f, BreathingFrame {
                    focal: vec![s],
                    applied: raw.applied,
                    crop_y: raw.crop_origin,
                    crop_h: raw.crop_extent,
                });
            }
        }

        if multi_frames.is_empty() {
            continue;
        }

        let mut run_start = 0usize;
        for idx in 1..=multi_frames.len() {
            let ends = idx == multi_frames.len() || {
                let prev = raw_frames[multi_frames[idx - 1]].as_ref().unwrap().start_us;
                let now  = raw_frames[multi_frames[idx]].as_ref().unwrap().start_us;
                // Split on backward or equal start times as well as large gaps so non-advancing
                // clocks don't collapse distinct frames into one deduplicated timeline.
                !now.is_finite() || !prev.is_finite() || now <= prev || now - prev > RUN_GAP_US
            };
            if !ends { continue; }

            let run = &multi_frames[run_start..idx];
            let pts: Vec<(f64, f64)> = run.iter()
                .flat_map(|&f| raw_frames[f].as_ref().unwrap().samples.iter().copied())
                .collect();
            let timeline = BreathingTimeline::new(pts);

            let evaluated: Vec<(usize, Option<BreathingFrame>)> = run.par_iter()
                .map(|&f| (f, eval_multi_frame(raw_frames[f].as_ref().unwrap(), &timeline, readout_direction)))
                .collect();
            for (f, bf) in evaluated {
                if let Some(bf) = bf {
                    resolved.set(f, bf);
                }
            }
            run_start = idx;
        }
    }

    resolved.hold_within(parts, BreathingFrame::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_average_matches_analytic_integrals() {
        // Linear ramp: B(t) = 1.0 + 0.001 * t over [0, 100]
        let tl = BreathingTimeline::new(vec![(0.0, 1.0), (50.0, 1.05), (100.0, 1.10)]);
        // Exposure [10, 30] -> midpoint is 20 -> exact average = 1.02
        assert!((tl.average(10.0, 30.0) - 1.02).abs() < 1e-12);
        // Piecewise corner: B(0)=1.0, B(10)=1.04, B(20)=1.04 -> average over [0, 20] = (1.02*10 + 1.04*10)/20 = 1.03
        let corner = BreathingTimeline::new(vec![(0.0, 1.0), (10.0, 1.04), (20.0, 1.04)]);
        assert!((corner.average(0.0, 20.0) - 1.03).abs() < 1e-12);
        // Clamped flat outside sample bounds: [-10, 10] -> (-10..0 at 1.0, 0..10 avg 1.02) -> 1.01
        assert!((corner.average(-10.0, 10.0) - 1.01).abs() < 1e-12);
        // Large camera clock (10 hours) still has full precision
        let base = 36_000_000_000.0;
        let shifted = BreathingTimeline::new(vec![(base, 1.0), (base + 10.0, 1.04), (base + 20.0, 1.04)]);
        assert!((shifted.average(base, base + 20.0) - 1.03).abs() < 1e-12);
    }
}
