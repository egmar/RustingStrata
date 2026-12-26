//! Issue #17: client-side metrics history — a fixed-size ring buffer of
//! timestamped stats samples plus the pure sparkline rendering on top of it.
//!
//! The engine exposes no time-series history (`GET /api/stats` is a
//! snapshot), so trend visibility is built here from the poll samples the
//! UI already receives. Semantics, decided and documented for #16's
//! variable cadence:
//!
//! - **Sample-count FIFO.** A sample is recorded on every successful stats
//!   arrival (`Msg::Stats`), never on a fixed schedule. The buffer holds the
//!   last [`HISTORY_CAPACITY`] samples, so the window *duration* follows the
//!   user's cadence: ~30 s at 250 ms, ~60 s at the 500 ms default, ~2 min at
//!   1 s, ~4 min at 2 s. While polling is paused no samples arrive and the
//!   buffer (and every sparkline) simply freezes — no special-casing.
//! - **Clears.** The buffer is cleared on engine restart (the app clears it
//!   next to `stats = None` in `Msg::RestartEngine`) and on model change
//!   ([`History::push`] compares the stats `model` field against the previous
//!   sample's; unload to no-model counts as a change). Runtime only — nothing
//!   is persisted across app restarts.
//! - **Rendering.** reactor 0.101's declarative layer has no polyline/path
//!   geometry primitive (its `ObjectType` offers `Line`/`Rectangle`/
//!   `Ellipse` shapes and a `Canvas` panel, but nothing that draws a
//!   connected series in one element). Composing ~120 `Line` segments per
//!   card inside a `Canvas` was rejected: the shape-in-canvas coordinate
//!   semantics are unverified in this stack, the app cannot be run here to
//!   verify them (no engine start, no settings store), and every 100 ms
//!   `drain()` tick re-diffs the whole page, so hundreds of extra shape
//!   elements would ride along on each tick. The documented fallback is used
//!   instead: one monospace `TextBlock` of block characters (▁▂▃▄▅▆▇█) per
//!   live gauge card, whose text changes only when a new sample arrives —
//!   between samples the declaration is identical, so reconciliation is a
//!   no-op diff and no relayout happens beyond the existing render loop.

use std::collections::VecDeque;

/// Issue #17: how many samples the ring buffer keeps. 120 samples ≈ 60 s at
/// the default 500 ms Monitor cadence (the window scales with the cadence —
/// see the module docs).
pub const HISTORY_CAPACITY: usize = 120;

/// Issue #17: how many block characters wide a sparkline is drawn. Fits the
/// ~280 px inner width of a Monitor gauge card at 14 px Cascadia Code
/// (issue #75: was Consolas) with margin.
pub const SPARKLINE_COLUMNS: usize = 32;

/// The block characters a sparkline is drawn with, lowest to highest level.
pub const SPARK_CHARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// The metrics the history records and can draw a sparkline for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// Device memory in use (bytes).
    VramUsed,
    /// CPU percent.
    Cpu,
    /// Engine process resident memory (bytes).
    Rss,
    /// Live prefill rate (tok/s).
    PrefillTokS,
    /// Live decode rate (tok/s). The engine's `live_decode_tok_s` field
    /// (#20) feeds it via [`Sample::from_stats`]; the Monitor's Live decode
    /// gauge card (#92) renders the value and this series' sparkline.
    DecodeTokS,
}

/// One timestamped stats sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// Unix epoch milliseconds when the sample was taken.
    pub at_ms: u64,
    /// Device memory in use, bytes; None when the stats carried no VRAM.
    pub vram_used_bytes: Option<u64>,
    /// CPU percent; None when the stats carried no system block.
    pub cpu_pct: Option<f64>,
    /// Engine process RSS, bytes.
    pub rss_bytes: Option<u64>,
    /// Live prefill rate, tok/s.
    pub prefill_tok_s: Option<f64>,
    /// Live decode rate, tok/s; None when the payload carries no
    /// `live_decode_tok_s` (issues #17/#92).
    pub decode_tok_s: Option<f64>,
}

impl Sample {
    /// Extract one sample from a `GET /api/stats` payload. Missing fields
    /// become None — a sample is recorded even when only some metrics are
    /// present, so one malformed payload cannot blank the whole window.
    /// Pure, unit-tested.
    pub fn from_stats(stats: &serde_json::Value, at_ms: u64) -> Sample {
        Sample {
            at_ms,
            vram_used_bytes: stats["vram"]
                .as_array()
                .and_then(|v| v.first())
                .and_then(|v| v.as_u64()),
            cpu_pct: stats["system"]["cpu_pct"].as_f64(),
            rss_bytes: stats["system"]["rss"].as_u64(),
            prefill_tok_s: stats["live_prefill_tok_s"].as_f64(),
            decode_tok_s: stats["live_decode_tok_s"].as_f64(),
        }
    }

    /// This sample's value for one metric, if it reported it.
    fn get(&self, metric: Metric) -> Option<f64> {
        match metric {
            Metric::VramUsed => self.vram_used_bytes.map(|b| b as f64),
            Metric::Cpu => self.cpu_pct,
            Metric::Rss => self.rss_bytes.map(|b| b as f64),
            Metric::PrefillTokS => self.prefill_tok_s,
            Metric::DecodeTokS => self.decode_tok_s,
        }
    }
}

/// Unix epoch milliseconds now, for timestamping samples. Pure wrapper so
/// tests can pass explicit timestamps instead.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The fixed-size ring buffer of samples. Oldest evicted FIFO once full.
pub struct History {
    capacity: usize,
    samples: VecDeque<Sample>,
    /// The model key of the last pushed sample; None before the first.
    model: Option<String>,
}

impl History {
    pub fn new(capacity: usize) -> History {
        History {
            capacity: capacity.max(1),
            samples: VecDeque::new(),
            model: None,
        }
    }

    /// Record one sample. When `model` differs from the previous sample's
    /// model key the buffer is cleared first (issue #17: history resets on
    /// model change — including unload to no model) and the call returns
    /// true so the caller can log it. Once full, the oldest sample is
    /// evicted FIFO. Pure, unit-tested.
    pub fn push(&mut self, sample: Sample, model: &str) -> bool {
        let changed = self.model.as_deref().is_some_and(|m| m != model);
        if changed {
            self.samples.clear();
        }
        self.model = Some(model.to_string());
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
        changed
    }

    /// Drop every sample (engine restart). The model key is kept, so the
    /// first sample after the restart does not read as a model change.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Buffered sample count. Part of the buffer's public contract; the unit
    /// tests exercise it (same keep-for-callers pattern as
    /// markdown::strip_fences).
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether the buffer holds no samples yet. See len().
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The buffered samples, oldest first. See len().
    #[allow(dead_code)]
    pub fn samples(&self) -> &VecDeque<Sample> {
        &self.samples
    }

    /// One metric's values across the window, oldest first. Samples that did
    /// not report the metric are skipped, so a sparkline shows the reported
    /// values in arrival order rather than inventing zeros for gaps. Pure,
    /// unit-tested.
    pub fn series(&self, metric: Metric) -> Vec<f64> {
        self.samples.iter().filter_map(|s| s.get(metric)).collect()
    }
}

/// Render `values` as a sparkline string of at most `columns` block
/// characters. Values are normalized against the series' own min/max — the
/// minimum maps to '▁', the maximum to '█' — so the shape is relative to the
/// window, not to an absolute scale. A flat series (min == max) renders every
/// column at the middle level '▄' rather than looking like zero. A series
/// longer than `columns` is bucketed into consecutive groups (averaged) so
/// the shape survives at a fixed width. Empty input or zero columns yields an
/// empty string. Pure, unit-tested.
pub fn sparkline(values: &[f64], columns: usize) -> String {
    if values.is_empty() || columns == 0 {
        return String::new();
    }
    let bucketed: Vec<f64> = if values.len() > columns {
        let size = values.len().div_ceil(columns);
        values
            .chunks(size)
            .map(|c| c.iter().sum::<f64>() / c.len() as f64)
            .collect()
    } else {
        values.to_vec()
    };
    let min = bucketed.iter().copied().fold(f64::INFINITY, f64::min);
    let max = bucketed
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let span = max - min;
    bucketed
        .iter()
        .map(|v| {
            let level = if span <= 0.0 {
                SPARK_CHARS.len() / 2 - 1
            } else {
                (((v - min) / span) * (SPARK_CHARS.len() - 1) as f64)
                    .round()
                    .clamp(0.0, (SPARK_CHARS.len() - 1) as f64) as usize
            };
            SPARK_CHARS[level]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at_ms: u64, vram: Option<u64>, cpu: Option<f64>) -> Sample {
        Sample {
            at_ms,
            vram_used_bytes: vram,
            cpu_pct: cpu,
            rss_bytes: None,
            prefill_tok_s: None,
            decode_tok_s: None,
        }
    }

    #[test]
    fn ring_buffer_evicts_oldest_fifo_once_full() {
        let mut h = History::new(3);
        for i in 0..5 {
            h.push(sample(i, Some(i), None), "m");
        }
        assert_eq!(h.len(), 3);
        let kept: Vec<u64> = h.samples().iter().map(|s| s.at_ms).collect();
        assert_eq!(kept, vec![2, 3, 4]);
    }

    #[test]
    fn ring_buffer_keeps_timestamped_samples_in_order() {
        let mut h = History::new(10);
        h.push(sample(1_000, Some(1), None), "m");
        h.push(sample(2_000, Some(2), None), "m");
        let samples: Vec<&Sample> = h.samples().iter().collect();
        assert_eq!(samples[0].at_ms, 1_000);
        assert_eq!(samples[1].at_ms, 2_000);
        assert_eq!(samples[1].vram_used_bytes, Some(2));
    }

    #[test]
    fn clear_empties_the_buffer_but_keeps_the_model_key() {
        let mut h = History::new(10);
        h.push(sample(1, Some(1), None), "m");
        h.clear();
        assert!(h.is_empty());
        // Same model after the clear: not a model change.
        assert!(!h.push(sample(2, Some(2), None), "m"));
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn model_change_clears_the_buffer_and_reports_it() {
        let mut h = History::new(10);
        assert!(!h.push(sample(1, Some(1), None), "a")); // first sample: no prior model
        h.push(sample(2, Some(2), None), "a");
        assert!(h.push(sample(3, Some(3), None), "b")); // model change
        assert_eq!(h.len(), 1);
        assert_eq!(h.samples()[0].at_ms, 3);
        // Unload to no model is a change too.
        assert!(h.push(sample(4, None, None), ""));
        assert_eq!(h.len(), 1);
        // Staying on no model is not.
        assert!(!h.push(sample(5, None, None), ""));
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn capacity_is_clamped_to_at_least_one() {
        let mut h = History::new(0);
        h.push(sample(1, None, None), "m");
        h.push(sample(2, None, None), "m");
        assert_eq!(h.len(), 1);
        assert_eq!(h.samples()[0].at_ms, 2);
    }

    #[test]
    fn from_stats_extracts_the_monitored_fields() {
        let stats = serde_json::json!({
            "model": "qwen",
            "vram": [5_000_000_000u64, 8_000_000_000u64],
            "system": { "cpu_pct": 42.5, "rss": 1_500_000_000u64 },
            "live_prefill_tok_s": 600.0,
        });
        let s = Sample::from_stats(&stats, 7);
        assert_eq!(s.at_ms, 7);
        assert_eq!(s.vram_used_bytes, Some(5_000_000_000));
        assert_eq!(s.cpu_pct, Some(42.5));
        assert_eq!(s.rss_bytes, Some(1_500_000_000));
        assert_eq!(s.prefill_tok_s, Some(600.0));
        assert_eq!(s.decode_tok_s, None); // this payload carries no live_decode_tok_s
    }

    #[test]
    fn from_stats_tolerates_missing_fields() {
        let s = Sample::from_stats(&serde_json::json!({"model": null}), 1);
        assert_eq!(s.vram_used_bytes, None);
        assert_eq!(s.cpu_pct, None);
        assert_eq!(s.rss_bytes, None);
        assert_eq!(s.prefill_tok_s, None);
        assert_eq!(s.decode_tok_s, None);
    }

    #[test]
    fn decode_tok_s_flows_through_when_the_engine_reports_it() {
        // Issue #17: designed for the engine child "live decode tok/s" — the
        // moment the field appears in the payload it lands in the sample and
        // the series, with no further changes here.
        let stats = serde_json::json!({ "live_decode_tok_s": 83.5 });
        let s = Sample::from_stats(&stats, 1);
        assert_eq!(s.decode_tok_s, Some(83.5));
        let mut h = History::new(10);
        h.push(s, "m");
        assert_eq!(h.series(Metric::DecodeTokS), vec![83.5]);
    }

    #[test]
    fn decode_series_populates_from_poll_samples_and_resets_on_model_change() {
        // Issue #92: the Live decode card's sparkline draws this series —
        // samples carrying live_decode_tok_s fill it in arrival order,
        // samples without the field are skipped, and a model change clears
        // it (#17 semantics, shared by every metric).
        let mut h = History::new(10);
        h.push(
            Sample::from_stats(&serde_json::json!({ "live_decode_tok_s": 80.0 }), 1),
            "a",
        );
        h.push(Sample::from_stats(&serde_json::json!({}), 2), "a"); // no field: skipped
        h.push(
            Sample::from_stats(&serde_json::json!({ "live_decode_tok_s": 83.5 }), 3),
            "a",
        );
        assert_eq!(h.series(Metric::DecodeTokS), vec![80.0, 83.5]);
        assert!(h.push(
            Sample::from_stats(&serde_json::json!({ "live_decode_tok_s": 90.0 }), 4),
            "b"
        ));
        assert_eq!(h.series(Metric::DecodeTokS), vec![90.0]);
    }

    #[test]
    fn series_skips_samples_that_did_not_report_the_metric() {
        let mut h = History::new(10);
        h.push(sample(1, Some(10), None), "m");
        h.push(sample(2, None, Some(50.0)), "m");
        h.push(sample(3, Some(30), None), "m");
        assert_eq!(h.series(Metric::VramUsed), vec![10.0, 30.0]);
        assert_eq!(h.series(Metric::Cpu), vec![50.0]);
        assert_eq!(h.series(Metric::Rss), Vec::<f64>::new());
    }

    #[test]
    fn sparkline_maps_min_to_lowest_and_max_to_highest_block() {
        // 0 -> level 0, 5 -> (5/10)*7 = 3.5 -> round -> level 4, 10 -> level 7.
        assert_eq!(sparkline(&[0.0, 5.0, 10.0], 8), "▁▅█");
    }

    #[test]
    fn sparkline_renders_a_flat_series_at_the_middle_level() {
        assert_eq!(sparkline(&[7.0, 7.0, 7.0], 8), "▄▄▄");
    }

    #[test]
    fn sparkline_buckets_long_series_to_the_column_count() {
        let values: Vec<f64> = (0..120).map(|i| i as f64).collect();
        let s = sparkline(&values, 32);
        assert_eq!(s.chars().count(), 30); // 120 / ceil(120/32)=4 -> 30 buckets
        assert!(s.starts_with('▁'));
        assert!(s.ends_with('█'));
    }

    #[test]
    fn sparkline_handles_degenerate_inputs() {
        assert_eq!(sparkline(&[], 8), "");
        assert_eq!(sparkline(&[1.0], 0), "");
        assert_eq!(sparkline(&[3.0], 8), "▄"); // single point: flat -> middle
    }
}
