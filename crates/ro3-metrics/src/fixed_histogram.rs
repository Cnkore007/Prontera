//! Fixed, non-cumulative histogram buckets matching the upstream server.

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};

/// Upper bounds used by the upstream `FixedHistogram.DefaultBounds`.
pub const DEFAULT_BOUNDS: [f64; 36] = [
    0.001,
    0.002,
    0.005,
    0.01,
    0.02,
    0.05,
    0.1,
    0.2,
    0.5,
    1.0,
    2.0,
    3.0,
    5.0,
    8.0,
    10.0,
    15.0,
    20.0,
    30.0,
    40.0,
    50.0,
    60.0,
    80.0,
    100.0,
    150.0,
    200.0,
    300.0,
    500.0,
    750.0,
    1000.0,
    2000.0,
    3000.0,
    5000.0,
    10000.0,
    30000.0,
    60000.0,
    f64::MAX,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistogramError {
    InvalidBounds,
    InvalidValue,
}

impl std::fmt::Display for HistogramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidBounds => {
                f.write_str("bounds must be positive, finite and strictly increasing")
            }
            Self::InvalidValue => f.write_str("value must be finite and non-negative"),
        }
    }
}

impl std::error::Error for HistogramError {}

#[derive(Debug)]
pub struct FixedHistogram {
    bounds: Vec<f64>,
    buckets: Vec<AtomicU64>,
    sum_micros: AtomicU64,
    min_micros: AtomicU64,
    max_micros: AtomicU64,
}

impl Default for FixedHistogram {
    fn default() -> Self {
        Self::new(DEFAULT_BOUNDS).expect("default histogram bounds are valid")
    }
}

impl FixedHistogram {
    pub fn new(bounds: impl Into<Vec<f64>>) -> Result<Self, HistogramError> {
        let bounds = bounds.into();
        if bounds.is_empty()
            || bounds
                .iter()
                .any(|bound| !bound.is_finite() || *bound <= 0.0)
            || bounds.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(HistogramError::InvalidBounds);
        }
        let buckets = (0..bounds.len()).map(|_| AtomicU64::new(0)).collect();
        Ok(Self {
            bounds,
            buckets,
            sum_micros: AtomicU64::new(0),
            min_micros: AtomicU64::new(u64::MAX),
            max_micros: AtomicU64::new(0),
        })
    }

    /// Records one value. Values are bucketed by their original millisecond value,
    /// while sum/min/max use upstream's truncated microsecond representation.
    pub fn record(&self, value: f64) -> Result<(), HistogramError> {
        if !value.is_finite() || value < 0.0 {
            return Err(HistogramError::InvalidValue);
        }
        let micros = (value * 1000.0).min(i64::MAX as f64 / 1024.0) as u64;
        let bucket = self
            .bounds
            .partition_point(|bound| *bound < value)
            .min(self.buckets.len() - 1);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
        update_min(&self.min_micros, micros);
        update_max(&self.max_micros, micros);
        Ok(())
    }

    pub fn snapshot(&self) -> HistogramSnapshot {
        let buckets: Vec<u64> = self
            .buckets
            .iter()
            .map(|bucket| bucket.load(Ordering::Relaxed))
            .collect();
        let count = buckets.iter().sum();
        let max_micros = self.max_micros.load(Ordering::Relaxed);
        let max = max_micros as f64 / 1000.0;
        let min = if count == 0 {
            0.0
        } else {
            self.min_micros.load(Ordering::Relaxed) as f64 / 1000.0
        };
        let p50 = quantile(count, &self.bounds, &buckets, max, 0.5);
        let p99 = quantile(count, &self.bounds, &buckets, max, 0.99);
        HistogramSnapshot {
            count,
            sum: self.sum_micros.load(Ordering::Relaxed) as f64 / 1000.0,
            min,
            max,
            p50,
            p99,
            bounds: self.bounds.clone(),
            buckets,
        }
    }
}

fn update_min(target: &AtomicU64, value: u64) {
    let mut old = target.load(Ordering::Relaxed);
    while value < old {
        match target.compare_exchange_weak(old, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(previous) => old = previous,
        }
    }
}

fn update_max(target: &AtomicU64, value: u64) {
    let mut old = target.load(Ordering::Relaxed);
    while value > old {
        match target.compare_exchange_weak(old, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(previous) => old = previous,
        }
    }
}

fn quantile(count: u64, bounds: &[f64], buckets: &[u64], max: f64, q: f64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let target = (count as f64 * q).ceil().max(1.0) as u64;
    let mut cumulative = 0u64;
    for (bound, bucket) in bounds.iter().zip(buckets) {
        cumulative += *bucket;
        if cumulative >= target {
            return bound.min(max);
        }
    }
    max
}

#[derive(Debug, Clone, Serialize)]
pub struct HistogramSnapshot {
    pub count: u64,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    pub p50: f64,
    pub p99: f64,
    pub bounds: Vec<f64>,
    pub buckets: Vec<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn default_bounds_match_upstream() {
        let expected = [
            0.001,
            0.002,
            0.005,
            0.01,
            0.02,
            0.05,
            0.1,
            0.2,
            0.5,
            1.0,
            2.0,
            3.0,
            5.0,
            8.0,
            10.0,
            15.0,
            20.0,
            30.0,
            40.0,
            50.0,
            60.0,
            80.0,
            100.0,
            150.0,
            200.0,
            300.0,
            500.0,
            750.0,
            1000.0,
            2000.0,
            3000.0,
            5000.0,
            10000.0,
            30000.0,
            60000.0,
            f64::MAX,
        ];
        assert_eq!(DEFAULT_BOUNDS, expected);
        assert_eq!(DEFAULT_BOUNDS.len(), 36);
        assert!(DEFAULT_BOUNDS.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(DEFAULT_BOUNDS[35], f64::MAX);
        assert_eq!(FixedHistogram::default().snapshot().bounds, expected);
    }

    #[test]
    fn rejects_invalid_bounds_and_values() {
        for bounds in [
            vec![],
            vec![0.0],
            vec![-1.0],
            vec![f64::NAN],
            vec![f64::INFINITY],
            vec![1.0, 1.0],
            vec![2.0, 1.0],
        ] {
            assert_eq!(
                FixedHistogram::new(bounds).unwrap_err(),
                HistogramError::InvalidBounds
            );
        }
        let histogram = FixedHistogram::default();
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            assert_eq!(histogram.record(value), Err(HistogramError::InvalidValue));
        }
        assert_eq!(histogram.snapshot().count, 0);
    }

    #[test]
    fn buckets_are_disjoint_upper_bounds_with_overflow() {
        let histogram = FixedHistogram::default();
        for value in [0.0, 0.001, 0.0011, f64::MAX] {
            histogram.record(value).unwrap();
        }
        let snapshot = histogram.snapshot();
        assert_eq!(snapshot.count, 4);
        assert_eq!(snapshot.buckets[0], 2);
        assert_eq!(snapshot.buckets[1], 1);
        assert_eq!(snapshot.buckets[35], 1);
        assert_eq!(snapshot.buckets.iter().sum::<u64>(), snapshot.count);
        let cap = i64::MAX as f64 / 1024.0;
        assert_eq!(snapshot.sum, (cap + 2.0) / 1000.0);
        assert_eq!(snapshot.min, 0.0);
        assert_eq!(snapshot.max, cap / 1000.0);
    }

    #[test]
    fn quantiles_use_nearest_rank_and_empty_snapshot_is_zero() {
        let empty = FixedHistogram::default().snapshot();
        assert_eq!(empty.count, 0);
        assert_eq!(empty.sum, 0.0);
        assert_eq!(empty.min, 0.0);
        assert_eq!(empty.max, 0.0);
        assert_eq!(empty.p50, 0.0);
        assert_eq!(empty.p99, 0.0);

        let histogram = FixedHistogram::new([10.0, 50.0, 100.0, f64::MAX]).unwrap();
        for value in 1..=100 {
            histogram.record(value as f64).unwrap();
        }
        let snapshot = histogram.snapshot();
        assert_eq!(snapshot.count, 100);
        assert_eq!(snapshot.p50, 50.0);
        assert_eq!(snapshot.p99, 100.0);
        assert_eq!(snapshot.p50, 50.0);
        assert_eq!(
            snapshot
                .bounds
                .iter()
                .position(|bound| *bound == snapshot.p50),
            Some(1)
        );
    }

    #[test]
    fn concurrent_records_are_not_lost() {
        let histogram = Arc::new(FixedHistogram::default());
        let mut threads = Vec::new();
        for thread_id in 0..8 {
            let histogram = histogram.clone();
            threads.push(thread::spawn(move || {
                let mut sum = 0u64;
                for index in 0..10_000u64 {
                    let value = thread_id * 10_000 + index;
                    histogram.record(value as f64).unwrap();
                    sum += value;
                }
                sum
            }));
        }
        let expected: u64 = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum();
        let snapshot = histogram.snapshot();
        assert_eq!(snapshot.count, 80_000);
        assert_eq!(snapshot.buckets.iter().sum::<u64>(), 80_000);
        assert_eq!(snapshot.sum, expected as f64);
    }
}
