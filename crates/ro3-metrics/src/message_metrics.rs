//! Process-lifetime inbound/outbound message counters.
//!
//! Label creation is bounded to 4096 keys. One slot is reserved for the
//! upstream `u32::MAX` overflow label, so the snapshot can never exceed the cap.
//! Unregistered inbound ids share a small discovery budget; an attacker cannot
//! consume every per-id slot, and existing labels are never evicted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;

use crate::{FixedHistogram, HistogramSnapshot};

pub const MAX_MESSAGE_LABELS: usize = 4096;
pub const OVERFLOW_MESSAGE_ID: u32 = u32::MAX;
/// First-seen, unregistered inbound ids may get their own label only within this
/// budget. Protocol routes register their ids before accepting client traffic.
pub const MAX_UNREGISTERED_INBOUND_LABELS: usize = 64;

#[derive(Default)]
pub struct MessageMetrics {
    inbound: Mutex<InboundTable>,
    outbound: Mutex<OutboundTable>,
    registered_ids: Mutex<HashSet<u32>>,
}

#[derive(Default)]
struct InboundTable {
    labels: HashMap<u32, Arc<InboundCounters>>,
    unregistered_labels: usize,
}

#[derive(Default)]
struct OutboundTable {
    labels: HashMap<u32, Arc<OutboundCounters>>,
}

struct InboundCounters {
    count: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
    handling_ms: FixedHistogram,
}

impl Default for InboundCounters {
    fn default() -> Self {
        Self {
            count: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            handling_ms: FixedHistogram::default(),
        }
    }
}

#[derive(Default)]
struct OutboundCounters {
    count: AtomicU64,
    bytes: AtomicU64,
}

impl MessageMetrics {
    /// Reserves a per-id inbound label for a protocol-known message. Registration
    /// is idempotent and does not evict or reset any existing counters.
    pub fn register_id(&self, id: u32) {
        self.registered_ids.lock().insert(id);
    }

    /// Starts one inbound measurement. The count is visible before this returns.
    pub fn begin_inbound(&self, id: u32) -> RequestMeasurement {
        self.begin_inbound_at(id, Instant::now())
    }

    /// Starts an inbound measurement at an explicit receipt time. The caller can
    /// capture this before queueing so handling time includes queue wait.
    pub fn begin_inbound_at(&self, id: u32, received_at: Instant) -> RequestMeasurement {
        let counters = {
            let mut table = self.inbound.lock();
            let registered = self.registered_ids.lock().contains(&id);
            inbound_counters(&mut table, id, registered)
        };
        counters.count.fetch_add(1, Ordering::Relaxed);
        RequestMeasurement {
            counters,
            received_at,
            completed: AtomicBool::new(false),
        }
    }

    /// Records a frame only after its complete socket write succeeded.
    pub fn record_outbound(&self, id: u32, bytes: u64) {
        let counters = {
            let mut table = self.outbound.lock();
            outbound_counters(&mut table, id)
        };
        counters.count.fetch_add(1, Ordering::Relaxed);
        counters.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn inbound_snapshot(&self) -> BTreeMap<u32, InboundSnapshot> {
        self.inbound
            .lock()
            .labels
            .iter()
            .map(|(id, counters)| (*id, counters.snapshot()))
            .collect()
    }

    pub fn outbound_snapshot(&self) -> BTreeMap<u32, OutboundSnapshot> {
        self.outbound
            .lock()
            .labels
            .iter()
            .map(|(id, counters)| (*id, counters.snapshot()))
            .collect()
    }

    pub fn snapshot(&self) -> MessageMetricsSnapshot {
        MessageMetricsSnapshot {
            inbound: self.inbound_snapshot(),
            outbound: self.outbound_snapshot(),
        }
    }
}

fn label_key(labels: &HashMap<u32, impl Sized>, id: u32) -> u32 {
    if labels.contains_key(&id)
        || id == OVERFLOW_MESSAGE_ID
        || labels.len() < MAX_MESSAGE_LABELS - 1
    {
        id
    } else {
        OVERFLOW_MESSAGE_ID
    }
}

fn inbound_counters(table: &mut InboundTable, id: u32, registered: bool) -> Arc<InboundCounters> {
    let key = if table.labels.contains_key(&id) || registered {
        id
    } else if id == OVERFLOW_MESSAGE_ID {
        OVERFLOW_MESSAGE_ID
    } else if table.unregistered_labels < MAX_UNREGISTERED_INBOUND_LABELS
        && table.labels.len() < MAX_MESSAGE_LABELS - 1
    {
        table.unregistered_labels += 1;
        id
    } else {
        OVERFLOW_MESSAGE_ID
    };
    table
        .labels
        .entry(key)
        .or_insert_with(|| Arc::new(InboundCounters::default()))
        .clone()
}

fn outbound_counters(table: &mut OutboundTable, id: u32) -> Arc<OutboundCounters> {
    let key = label_key(&table.labels, id);
    table
        .labels
        .entry(key)
        .or_insert_with(|| Arc::new(OutboundCounters::default()))
        .clone()
}

impl InboundCounters {
    fn snapshot(&self) -> InboundSnapshot {
        InboundSnapshot {
            count: self.count.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            handling_ms: self.handling_ms.snapshot(),
        }
    }
}

impl OutboundCounters {
    fn snapshot(&self) -> OutboundSnapshot {
        OutboundSnapshot {
            count: self.count.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
        }
    }
}

/// One inbound request. `complete` selects the completed counter; dropping the
/// measurement records handling time exactly once and selects failed otherwise.
pub struct RequestMeasurement {
    counters: Arc<InboundCounters>,
    received_at: Instant,
    completed: AtomicBool,
}

impl RequestMeasurement {
    pub fn complete(&self) {
        self.completed.store(true, Ordering::Relaxed);
    }
}

impl Drop for RequestMeasurement {
    fn drop(&mut self) {
        let handling_ms = self.received_at.elapsed().as_secs_f64() * 1000.0;
        let _ = self.counters.handling_ms.record(handling_ms);
        if self.completed.load(Ordering::Relaxed) {
            self.counters.completed.fetch_add(1, Ordering::Relaxed);
        } else {
            self.counters.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InboundSnapshot {
    pub count: u64,
    pub completed: u64,
    pub failed: u64,
    #[serde(rename = "handlingMs")]
    pub handling_ms: HistogramSnapshot,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutboundSnapshot {
    pub count: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MessageMetricsSnapshot {
    pub inbound: BTreeMap<u32, InboundSnapshot>,
    pub outbound: BTreeMap<u32, OutboundSnapshot>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_bounded_and_overflow_is_counted() {
        let metrics = MessageMetrics::default();
        for id in 0..(MAX_MESSAGE_LABELS - 1) as u32 {
            metrics.register_id(id);
            drop(metrics.begin_inbound(id));
        }
        for id in (MAX_MESSAGE_LABELS - 1) as u32..(MAX_MESSAGE_LABELS + 31) as u32 {
            drop(metrics.begin_inbound(id));
        }
        drop(metrics.begin_inbound(7));
        let snapshot = metrics.inbound_snapshot();
        assert_eq!(snapshot.len(), MAX_MESSAGE_LABELS);
        assert_eq!(snapshot[&7].count, 2);
        assert_eq!(snapshot[&OVERFLOW_MESSAGE_ID].count, 32);
        assert_eq!(snapshot[&OVERFLOW_MESSAGE_ID].failed, 32);

        for id in 0..(MAX_MESSAGE_LABELS - 1) as u32 {
            metrics.record_outbound(id, 1);
        }
        for id in (MAX_MESSAGE_LABELS - 1) as u32..(MAX_MESSAGE_LABELS + 31) as u32 {
            metrics.record_outbound(id, 2);
        }
        metrics.record_outbound(7, 3);
        let outbound = metrics.outbound_snapshot();
        assert_eq!(outbound.len(), MAX_MESSAGE_LABELS);
        assert_eq!(outbound[&7].count, 2);
        assert_eq!(outbound[&7].bytes, 4);
        assert_eq!(outbound[&OVERFLOW_MESSAGE_ID].count, 32);
        assert_eq!(outbound[&OVERFLOW_MESSAGE_ID].bytes, 64);
    }

    #[test]
    fn unknown_inbound_ids_cannot_consume_all_labels_or_evict_known_ids() {
        let metrics = MessageMetrics::default();
        metrics.register_id(31081);
        drop(metrics.begin_inbound(31081));
        let first_unknown = 100_000;
        let unknown_count = MAX_UNREGISTERED_INBOUND_LABELS * 4;
        for id in first_unknown..first_unknown + unknown_count as u32 {
            drop(metrics.begin_inbound(id));
        }
        let completed = metrics.begin_inbound(31081);
        completed.complete();
        drop(completed);
        // A newly registered route still gets its own label after the attack.
        metrics.register_id(31082);
        drop(metrics.begin_inbound(31082));

        let snapshot = metrics.inbound_snapshot();
        assert_eq!(snapshot[&31081].count, 2);
        assert_eq!(snapshot[&31081].completed, 1);
        assert_eq!(snapshot[&31082].count, 1);
        assert_eq!(
            snapshot[&OVERFLOW_MESSAGE_ID].count as usize,
            unknown_count - MAX_UNREGISTERED_INBOUND_LABELS
        );
        assert_eq!(snapshot.len(), 3 + MAX_UNREGISTERED_INBOUND_LABELS);
        // No attacker-chosen key displaced a legitimate label.
        assert!(snapshot.contains_key(&31081));
        assert!(snapshot.contains_key(&31082));
    }

    #[test]
    fn inbound_measurement_records_once() {
        let metrics = MessageMetrics::default();
        let completed = metrics.begin_inbound(31081);
        assert_eq!(metrics.inbound_snapshot()[&31081].count, 1);
        completed.complete();
        completed.complete();
        drop(completed);

        let failed = metrics.begin_inbound(31081);
        drop(failed);

        let snapshot = metrics.inbound_snapshot();
        let label = &snapshot[&31081];
        assert_eq!(label.count, 2);
        assert_eq!(label.completed, 1);
        assert_eq!(label.failed, 1);
        assert_eq!(label.handling_ms.count, 2);
    }
}
