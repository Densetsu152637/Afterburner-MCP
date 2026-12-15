//! A bounded in-memory time series of Afterburner polls, filled by the sampler.

use crate::layout::Snapshot;
use crate::view::{series_index, Selector};
use std::collections::{HashMap, VecDeque};

/// Describes one series: a source name on one GPU or instance.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesMeta {
    pub name: String,
    pub units: String,
    pub src_id: u32,
    pub index: Option<u32>,
}

#[derive(Debug)]
struct Sample {
    at_ms: u64,
    /// `(series id, value)`; unavailable values are absent.
    values: Vec<(usize, f32)>,
}

/// One series over the requested window.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesView<'a> {
    pub meta: &'a SeriesMeta,
    /// `(unix ms, value)`, oldest first, averaged into buckets if needed.
    pub points: Vec<(u64, f32)>,
    pub min: f32,
    pub max: f32,
    pub avg: f32,
    pub last: f32,
}

/// Ring of recent polls. Records a poll once, keyed by Afterburner's poll time.
#[derive(Debug)]
pub struct History {
    window_ms: u64,
    series: Vec<SeriesMeta>,
    lookup: HashMap<(String, Option<u32>), usize>,
    samples: VecDeque<Sample>,
    last_poll: Option<u32>,
}

impl History {
    /// Keeps polls for `window_ms` milliseconds.
    #[must_use]
    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms,
            series: Vec::new(),
            lookup: HashMap::new(),
            samples: VecDeque::new(),
            last_poll: None,
        }
    }

    /// Milliseconds of history kept.
    #[must_use]
    pub fn window_ms(&self) -> u64 {
        self.window_ms
    }

    /// Number of polls held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    fn series_id(&mut self, meta: SeriesMeta) -> usize {
        let key = (meta.name.clone(), meta.index);
        *self.lookup.entry(key).or_insert_with(|| {
            self.series.push(meta);
            self.series.len() - 1
        })
    }

    /// Records a poll unless it repeats the last one. Returns whether it was new.
    pub fn record(&mut self, snap: &Snapshot, now_ms: u64) -> bool {
        if self.last_poll == Some(snap.poll_time) {
            return false;
        }
        self.last_poll = Some(snap.poll_time);
        let values = snap
            .entries
            .iter()
            .filter_map(|e| {
                let value = e.value?;
                let meta = SeriesMeta {
                    name: e.name.clone(),
                    units: e.units.clone(),
                    src_id: e.src_id,
                    index: series_index(e),
                };
                Some((self.series_id(meta), value))
            })
            .collect();
        self.samples.push_back(Sample {
            at_ms: now_ms,
            values,
        });
        let oldest = now_ms.saturating_sub(self.window_ms);
        while self.samples.front().is_some_and(|s| s.at_ms < oldest) {
            self.samples.pop_front();
        }
        true
    }

    /// Series matching any selector, over polls at or after `since_ms`, each
    /// reduced to at most `max_points` points. Series without data are omitted.
    #[must_use]
    pub fn query(
        &self,
        selectors: &[Selector],
        since_ms: u64,
        max_points: usize,
    ) -> Vec<SeriesView<'_>> {
        let chosen = Selector::choose(
            selectors,
            self.series.iter().map(|m| (m.name.as_str(), m.src_id)),
        );
        chosen
            .into_iter()
            .filter_map(|id| {
                let points: Vec<(u64, f32)> = self
                    .samples
                    .iter()
                    .filter(|s| s.at_ms >= since_ms)
                    .filter_map(|s| {
                        s.values
                            .iter()
                            .find(|(sid, _)| *sid == id)
                            .map(|&(_, v)| (s.at_ms, v))
                    })
                    .collect();
                summarize(&self.series[id], points, max_points)
            })
            .collect()
    }
}

fn summarize(
    meta: &SeriesMeta,
    points: Vec<(u64, f32)>,
    max_points: usize,
) -> Option<SeriesView<'_>> {
    let last = points.last()?.1;
    let (min, max, sum) = points.iter().fold(
        (f32::INFINITY, f32::NEG_INFINITY, 0f64),
        |(lo, hi, sum), &(_, v)| (lo.min(v), hi.max(v), sum + f64::from(v)),
    );
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let avg = (sum / points.len() as f64) as f32;
    Some(SeriesView {
        meta,
        points: downsample(points, max_points),
        min,
        max,
        avg,
        last,
    })
}

/// Averages consecutive points into at most `max_points` buckets.
fn downsample(points: Vec<(u64, f32)>, max_points: usize) -> Vec<(u64, f32)> {
    let max_points = max_points.max(1);
    if points.len() <= max_points {
        return points;
    }
    // Bucket k holds points [k*n/max, (k+1)*n/max): sizes differ by at most one.
    let n = points.len();
    (0..max_points)
        .map(|k| &points[k * n / max_points..(k + 1) * n / max_points])
        .map(|c| {
            let n = c.len() as u64;
            let at = c.iter().map(|p| p.0).sum::<u64>() / n;
            #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
            let v = (c.iter().map(|p| f64::from(p.1)).sum::<f64>() / n as f64) as f32;
            (at, v)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{fixture::build, parse};

    fn snap(poll: u32, temp: f32, fps: f32) -> Snapshot {
        parse(&build(
            &[
                (b"GPU temperature", b"C", temp, 0, 0x00),
                (b"Framerate", b"FPS", fps, u32::MAX, 0x50),
            ],
            &[],
            poll,
        ))
        .expect("fixture")
    }

    fn sel(text: &str) -> Vec<Selector> {
        vec![Selector::new(text)]
    }

    #[test]
    fn records_each_poll_once_and_evicts_old_polls() {
        let mut h = History::new(10_000);
        assert!(h.record(&snap(1, 40.0, 60.0), 1_000));
        assert!(!h.record(&snap(1, 40.0, 60.0), 2_000), "same poll time");
        assert!(h.record(&snap(2, 41.0, 60.0), 2_000));
        assert!(h.record(&snap(3, 42.0, 60.0), 20_000));
        assert_eq!(h.len(), 1, "polls older than the window are dropped");
    }

    #[test]
    fn query_summarises_and_skips_unavailable_values() {
        let mut h = History::new(60_000);
        h.record(&snap(1, 40.0, f32::MAX), 1_000);
        h.record(&snap(2, 44.0, 90.0), 2_000);
        h.record(&snap(3, 42.0, 30.0), 3_000);
        let temp = h.query(&sel("gpu temperature"), 0, 100);
        assert_eq!(temp.len(), 1);
        assert_eq!((temp[0].min, temp[0].max, temp[0].last), (40.0, 44.0, 42.0));
        assert!((temp[0].avg - 42.0).abs() < 1e-4);
        let fps = h.query(&sel("framerate"), 0, 100);
        assert_eq!(fps[0].points, vec![(2_000, 90.0), (3_000, 30.0)]);
        assert_eq!(
            h.query(&sel("gpu temperature"), 2_500, 100)[0].points,
            vec![(3_000, 42.0)]
        );
        assert!(h.query(&sel("fan"), 0, 100).is_empty());
    }

    #[test]
    fn downsample_averages_into_buckets() {
        let points: Vec<(u64, f32)> = (0..10).map(|i| (i * 1000, i as f32)).collect();
        let out = downsample(points, 5);
        assert_eq!(
            out,
            vec![
                (500, 0.5),
                (2500, 2.5),
                (4500, 4.5),
                (6500, 6.5),
                (8500, 8.5)
            ]
        );
        assert_eq!(downsample(vec![(1, 1.0)], 0).len(), 1);
        let many: Vec<(u64, f32)> = (0..121).map(|i| (i, 1.0)).collect();
        assert_eq!(
            downsample(many, 120).len(),
            120,
            "121 points into 120, not 61"
        );
    }
}
