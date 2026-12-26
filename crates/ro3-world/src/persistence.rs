//! Non-blocking, per-role ordered, bounded-concurrency checkpoint persistence queue.
//!
//! Periodic and retry final position checkpoints are dispatched off the 50 ms world loop
//! through [`AsyncCheckpointQueue`]. Each role has at most one write in flight so SQLite
//! updates commit in strictly monotonic revision order, newer snapshots for a busy role
//! coalesce in place, and total concurrency is capped at [`MAX_INFLIGHT_CHECKPOINTS`] so
//! background checkpoints feed `ro3-db` group commit without saturating its write channel.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use ro3_db::DbError;
use tokio::sync::mpsc;

use crate::{Checkpoint, CheckpointStore, WorldMetrics};

/// Maximum concurrent asynchronous checkpoint writes in flight.
///
/// Sized to feed `ro3-db` group commit (`max_group_jobs = 64`) while leaving ample room in
/// the 1024-slot database writer queue for commit-before-reply gameplay writes.
pub(crate) const MAX_INFLIGHT_CHECKPOINTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointKind {
    Periodic,
    Final,
}

pub(crate) struct CheckpointCompletion {
    pub role_id: i64,
    pub checkpoint: Checkpoint,
    pub kind: CheckpointKind,
    pub result: Result<(), DbError>,
}

pub(crate) struct AsyncCheckpointQueue {
    /// Active writes by `role_id`: `(revision, kind)`. At most one per role guarantees
    /// monotonic commit order so an older write can never overwrite a newer checkpoint.
    in_flight: HashMap<i64, (u64, CheckpointKind)>,
    /// Latest coalesced checkpoint waiting for either its own role's in-flight write or a
    /// global concurrency slot to complete.
    queued: HashMap<i64, (Checkpoint, CheckpointKind)>,
    /// FIFO dispatch order matching the exact key set of `queued`.
    queued_order: VecDeque<i64>,
    tx: mpsc::UnboundedSender<CheckpointCompletion>,
    rx: mpsc::UnboundedReceiver<CheckpointCompletion>,
}

impl Default for AsyncCheckpointQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncCheckpointQueue {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            in_flight: HashMap::new(),
            queued: HashMap::new(),
            queued_order: VecDeque::new(),
            tx,
            rx,
        }
    }

    pub(crate) fn enqueue(
        &mut self,
        store: &Arc<dyn CheckpointStore>,
        checkpoint: Checkpoint,
        kind: CheckpointKind,
        metrics: &WorldMetrics,
    ) -> bool {
        let role_id = checkpoint.id;
        if let Some(&(in_flight_rev, in_flight_kind)) = self.in_flight.get(&role_id) {
            if checkpoint.revision < in_flight_rev {
                return false;
            }
            if checkpoint.revision == in_flight_rev
                && (kind == CheckpointKind::Periodic || in_flight_kind == CheckpointKind::Final)
            {
                return false;
            }
        }
        if let Some((queued_cp, queued_kind)) = self.queued.get_mut(&role_id) {
            if checkpoint.revision < queued_cp.revision {
                return false;
            }
            if checkpoint.revision == queued_cp.revision {
                if kind == CheckpointKind::Final && *queued_kind == CheckpointKind::Periodic {
                    *queued_cp = checkpoint;
                    *queued_kind = CheckpointKind::Final;
                    metrics
                        .checkpoint_async_coalesced
                        .fetch_add(1, Ordering::Relaxed);
                    return true;
                }
                return false;
            }
            let upgraded_kind =
                if *queued_kind == CheckpointKind::Final || kind == CheckpointKind::Final {
                    CheckpointKind::Final
                } else {
                    CheckpointKind::Periodic
                };
            *queued_cp = checkpoint;
            *queued_kind = upgraded_kind;
            metrics
                .checkpoint_async_coalesced
                .fetch_add(1, Ordering::Relaxed);
            return true;
        }
        if !self.in_flight.contains_key(&role_id) && self.in_flight.len() < MAX_INFLIGHT_CHECKPOINTS
        {
            self.spawn_write(store, checkpoint, kind, metrics);
        } else {
            self.queued.insert(role_id, (checkpoint, kind));
            self.queued_order.push_back(role_id);
        }
        true
    }

    pub(crate) async fn recv_completion(&mut self) -> Option<CheckpointCompletion> {
        if self.in_flight.is_empty() {
            std::future::pending::<Option<CheckpointCompletion>>().await
        } else {
            self.rx.recv().await
        }
    }

    pub(crate) fn on_completion(
        &mut self,
        store: &Arc<dyn CheckpointStore>,
        completion: &CheckpointCompletion,
        metrics: &WorldMetrics,
    ) {
        if self.in_flight.remove(&completion.role_id).is_some() {
            match completion.result {
                Ok(()) => {
                    metrics
                        .checkpoint_async_completed
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {
                    metrics
                        .checkpoint_async_failed
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        metrics
            .checkpoint_in_flight
            .store(self.in_flight.len() as u64, Ordering::Relaxed);
        if self.in_flight.len() < MAX_INFLIGHT_CHECKPOINTS {
            if let Some((checkpoint, kind)) = self.queued.remove(&completion.role_id) {
                self.queued_order.retain(|id| *id != completion.role_id);
                self.spawn_write(store, checkpoint, kind, metrics);
            }
        }
        self.dispatch_queued(store, metrics);
    }

    pub(crate) async fn drain_role(
        &mut self,
        store: &Arc<dyn CheckpointStore>,
        role_id: i64,
        metrics: &WorldMetrics,
    ) -> Vec<CheckpointCompletion> {
        if self.queued.contains_key(&role_id) && !self.in_flight.contains_key(&role_id) {
            self.queued_order.retain(|id| *id != role_id);
            self.queued_order.push_front(role_id);
            self.dispatch_queued(store, metrics);
        }
        let mut completions = Vec::new();
        while self.has_pending(role_id) {
            let Some(completion) = self.rx.recv().await else {
                break;
            };
            self.on_completion(store, &completion, metrics);
            completions.push(completion);
        }
        completions
    }

    pub(crate) async fn drain_all(
        &mut self,
        store: &Arc<dyn CheckpointStore>,
        metrics: &WorldMetrics,
    ) -> Vec<CheckpointCompletion> {
        let mut completions = Vec::new();
        while !self.is_empty() {
            let Some(completion) = self.rx.recv().await else {
                break;
            };
            self.on_completion(store, &completion, metrics);
            completions.push(completion);
        }
        completions
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.in_flight.is_empty() && self.queued.is_empty()
    }

    pub(crate) fn has_pending(&self, role_id: i64) -> bool {
        self.in_flight.contains_key(&role_id) || self.queued.contains_key(&role_id)
    }

    pub(crate) fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    pub(crate) fn queued_count(&self) -> usize {
        self.queued.len()
    }

    fn spawn_write(
        &mut self,
        store: &Arc<dyn CheckpointStore>,
        checkpoint: Checkpoint,
        kind: CheckpointKind,
        metrics: &WorldMetrics,
    ) {
        let role_id = checkpoint.id;
        self.in_flight.insert(role_id, (checkpoint.revision, kind));
        metrics
            .checkpoint_async_submitted
            .fetch_add(1, Ordering::Relaxed);
        metrics
            .checkpoint_in_flight
            .store(self.in_flight.len() as u64, Ordering::Relaxed);
        let store = Arc::clone(store);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = store.write_checkpoint(checkpoint).await;
            let _ = tx.send(CheckpointCompletion {
                role_id,
                checkpoint,
                kind,
                result,
            });
        });
    }

    fn dispatch_queued(&mut self, store: &Arc<dyn CheckpointStore>, metrics: &WorldMetrics) {
        let mut scanned = 0;
        let max_scan = self.queued_order.len();
        while self.in_flight.len() < MAX_INFLIGHT_CHECKPOINTS && scanned < max_scan {
            let Some(role_id) = self.queued_order.pop_front() else {
                break;
            };
            scanned += 1;
            if self.in_flight.contains_key(&role_id) {
                if self.queued.contains_key(&role_id) {
                    self.queued_order.push_back(role_id);
                }
                continue;
            }
            if let Some((checkpoint, kind)) = self.queued.remove(&role_id) {
                self.spawn_write(store, checkpoint, kind, metrics);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use bytes::Bytes;
    use ro3_db::{DbError, RoleStore};
    use tokio::sync::{mpsc, watch};

    use super::{AsyncCheckpointQueue, CheckpointKind, MAX_INFLIGHT_CHECKPOINTS};
    use crate::{
        mark_checkpoint_dirty, msg_id, reconnect, run_loop, Checkpoint, CheckpointStore, LoopState,
        SessionInit, WorldHandle, WorldMetrics,
    };

    struct GatedCheckpointStore {
        inner: Option<Arc<RoleStore>>,
        started_tx: watch::Sender<usize>,
        release_rx: watch::Receiver<bool>,
        in_flight: AtomicUsize,
        peak_in_flight: AtomicUsize,
        recorded: parking_lot::Mutex<Vec<Checkpoint>>,
        fail_next: AtomicBool,
    }

    impl GatedCheckpointStore {
        fn new(
            inner: Option<Arc<RoleStore>>,
            initially_open: bool,
        ) -> (Arc<Self>, watch::Receiver<usize>, watch::Sender<bool>) {
            let (started_tx, started_rx) = watch::channel(0);
            let (release_tx, release_rx) = watch::channel(initially_open);
            let store = Arc::new(Self {
                inner,
                started_tx,
                release_rx,
                in_flight: AtomicUsize::new(0),
                peak_in_flight: AtomicUsize::new(0),
                recorded: parking_lot::Mutex::new(Vec::new()),
                fail_next: AtomicBool::new(false),
            });
            (store, started_rx, release_tx)
        }
    }

    impl CheckpointStore for GatedCheckpointStore {
        fn write_checkpoint(
            &self,
            checkpoint: Checkpoint,
        ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + '_>> {
            Box::pin(async move {
                let active = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
                self.peak_in_flight.fetch_max(active, Ordering::AcqRel);
                self.started_tx.send_modify(|count| *count += 1);
                let mut release_rx = self.release_rx.clone();
                let _ = release_rx.wait_for(|open| *open).await;
                self.in_flight.fetch_sub(1, Ordering::AcqRel);
                self.recorded.lock().push(checkpoint);
                if self.fail_next.swap(false, Ordering::AcqRel) {
                    return Err(DbError::Closed);
                }
                if let Some(inner) = self.inner.as_ref() {
                    <RoleStore as CheckpointStore>::write_checkpoint(inner, checkpoint).await
                } else {
                    Ok(())
                }
            })
        }
    }

    fn start_test_loop(state: LoopState) -> WorldHandle {
        let limiter = state.limiter.clone();
        let metrics = state.metrics.clone();
        let (tx, rx) = mpsc::channel(64);
        let online = Arc::new(AtomicU64::new(1));
        let loop_online = online.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(run_loop(rx, state, loop_online, limiter));
        });
        WorldHandle {
            tx,
            online,
            next_session: Arc::new(AtomicU64::new(10)),
            metrics,
            message_metrics: None,
        }
    }

    fn sample_checkpoint(role_id: i64, revision: u64) -> Checkpoint {
        Checkpoint {
            id: role_id,
            revision,
            scene: 10111,
            pos: [revision as f32, 2.0, role_id as f32],
            face: 45.0,
        }
    }

    #[tokio::test]
    async fn slow_checkpoint_does_not_block_run_loop_ticks_or_other_roles() {
        let (root, roles, data) = crate::tests::checkpoint_fixture();
        let _cleanup = crate::tests::TestRoot(root);
        let (mut state, _writer) = crate::tests::checkpoint_state(roles.clone(), data).await;
        state.config.tick_ms = 10;
        state.config.position_save_interval = Duration::from_millis(1);
        let (gated, mut started_rx, release_tx) =
            GatedCheckpointStore::new(Some(roles.clone()), false);
        state.stores.checkpoints = gated.clone();
        let role_id = {
            let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
            role.pos = [42.0, 2.0, 43.0];
            role.face = 90.0;
            mark_checkpoint_dirty(role);
            role.row.id
        };
        let world = start_test_loop(state);

        tokio::time::timeout(
            Duration::from_secs(2),
            started_rx.wait_for(|count| *count >= 1),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(world.metrics.snapshot().checkpoint_in_flight, 1);

        let ticks_before = world.metrics.ticks_total.load(Ordering::Relaxed);
        let other_channel = crate::tests::test_channel().await;
        let other_session = world.next_session_id();
        let other_ctx = reconnect::ConnectionContext {
            connection_id: other_session,
            generation: other_channel.id(),
        };
        tokio::time::timeout(Duration::from_millis(500), async {
            world
                .attach(SessionInit {
                    id: other_session,
                    account: "other-role-acct".into(),
                    channel: other_channel,
                })
                .await
                .unwrap();
            world
                .message(other_ctx, msg_id::HEARTBEAT, Bytes::new())
                .await
                .unwrap();
        })
        .await
        .expect("other role commands must not block on slow checkpoint");

        tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if world.metrics.ticks_total.load(Ordering::Relaxed) >= ticks_before + 3 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("world loop ticks must keep advancing while checkpoint is blocked");
        assert_eq!(world.metrics.snapshot().checkpoint_in_flight, 1);

        let _ = release_tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = world.metrics.snapshot();
                if snap.checkpoint_in_flight == 0 && snap.checkpoint_async_completed >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let saved = roles.get(role_id).await.unwrap().unwrap();
        assert_eq!(
            (saved.pos_x, saved.pos_y, saved.pos_z, saved.face),
            (42.0, 2.0, 43.0, 90.0)
        );
        world.shutdown().await;
    }

    #[tokio::test]
    async fn per_role_coalescing_preserves_monotonic_revisions() {
        let (gated, mut started_rx, release_tx) = GatedCheckpointStore::new(None, false);
        let store: Arc<dyn CheckpointStore> = gated.clone();
        let metrics = WorldMetrics::default();
        let mut queue = AsyncCheckpointQueue::new();

        let cp1 = sample_checkpoint(7, 1);
        let accepted = queue.enqueue(&store, cp1, CheckpointKind::Periodic, &metrics);
        assert!(accepted);
        tokio::time::timeout(
            Duration::from_secs(2),
            started_rx.wait_for(|count| *count >= 1),
        )
        .await
        .unwrap()
        .unwrap();

        let cp2 = sample_checkpoint(7, 2);
        let accepted = queue.enqueue(&store, cp2, CheckpointKind::Periodic, &metrics);
        assert!(accepted);
        let cp3 = sample_checkpoint(7, 3);
        let accepted = queue.enqueue(&store, cp3, CheckpointKind::Periodic, &metrics);
        assert!(accepted);
        // Older revisions must be rejected rather than regressing the queued snapshot.
        let accepted = queue.enqueue(&store, cp2, CheckpointKind::Periodic, &metrics);
        assert!(!accepted);
        let accepted = queue.enqueue(&store, cp1, CheckpointKind::Periodic, &metrics);
        assert!(!accepted);
        assert_eq!(queue.in_flight_count(), 1);
        assert_eq!(queue.queued_count(), 1);

        let _ = release_tx.send(true);
        let drain = queue.drain_all(&store, &metrics);
        let completions = tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .unwrap();

        let completed_revs: Vec<u64> = completions
            .iter()
            .map(|item| item.checkpoint.revision)
            .collect();
        assert_eq!(completed_revs, vec![1, 3]);
        let recorded_revs: Vec<u64> = gated
            .recorded
            .lock()
            .iter()
            .map(|checkpoint| checkpoint.revision)
            .collect();
        assert_eq!(recorded_revs, vec![1, 3]);

        let snap = metrics.snapshot();
        assert_eq!(snap.checkpoint_async_submitted, 2);
        assert_eq!(snap.checkpoint_async_coalesced, 1);
        assert_eq!(snap.checkpoint_async_completed, 2);
        assert_eq!(snap.checkpoint_async_failed, 0);
        assert_eq!(snap.checkpoint_in_flight, 0);
        assert!(queue.is_empty());
    }

    #[tokio::test]
    async fn bounded_concurrency_caps_inflight_and_drains_all() {
        let (gated, mut started_rx, release_tx) = GatedCheckpointStore::new(None, false);
        let store: Arc<dyn CheckpointStore> = gated.clone();
        let metrics = WorldMetrics::default();
        let mut queue = AsyncCheckpointQueue::new();

        let total_roles = 80usize;
        for role_id in 1..=total_roles {
            let cp = sample_checkpoint(role_id as i64, 1);
            let accepted = queue.enqueue(&store, cp, CheckpointKind::Periodic, &metrics);
            assert!(accepted);
        }

        let expected_queued = total_roles - MAX_INFLIGHT_CHECKPOINTS;
        assert_eq!(queue.in_flight_count(), MAX_INFLIGHT_CHECKPOINTS);
        assert_eq!(queue.queued_count(), expected_queued);
        assert_eq!(
            metrics.checkpoint_in_flight.load(Ordering::Relaxed),
            MAX_INFLIGHT_CHECKPOINTS as u64
        );

        tokio::time::timeout(
            Duration::from_secs(2),
            started_rx.wait_for(|count| *count >= MAX_INFLIGHT_CHECKPOINTS),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            gated.peak_in_flight.load(Ordering::Acquire),
            MAX_INFLIGHT_CHECKPOINTS
        );

        let _ = release_tx.send(true);
        let drain = queue.drain_all(&store, &metrics);
        let completions = tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .unwrap();

        assert_eq!(completions.len(), total_roles);
        assert!(gated.peak_in_flight.load(Ordering::Acquire) <= MAX_INFLIGHT_CHECKPOINTS);
        let seen: HashSet<i64> = completions.iter().map(|item| item.role_id).collect();
        assert_eq!(seen.len(), total_roles);
        assert!(queue.is_empty());
        assert_eq!(queue.in_flight_count(), 0);
        assert_eq!(queue.queued_count(), 0);

        let snap = metrics.snapshot();
        assert_eq!(snap.checkpoint_async_submitted, total_roles as u64);
        assert_eq!(snap.checkpoint_async_completed, total_roles as u64);
        assert_eq!(snap.checkpoint_async_failed, 0);
        assert_eq!(snap.checkpoint_in_flight, 0);
    }

    #[tokio::test]
    async fn async_failure_marks_retry_and_shutdown_drains_inflight() {
        // Phase 1: transient async failure marks the role for retry and succeeds on retry.
        {
            let (root, roles, data) = crate::tests::checkpoint_fixture();
            let _cleanup = crate::tests::TestRoot(root);
            let (mut state, _writer) = crate::tests::checkpoint_state(roles.clone(), data).await;
            state.config.tick_ms = 10;
            state.config.position_save_interval = Duration::from_millis(25);
            let (gated, _started_rx, _release_tx) =
                GatedCheckpointStore::new(Some(roles.clone()), true);
            gated.fail_next.store(true, Ordering::Release);
            state.stores.checkpoints = gated;
            let role_id = {
                let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
                role.pos = [55.0, 2.0, 66.0];
                role.face = 180.0;
                mark_checkpoint_dirty(role);
                role.row.id
            };
            let world = start_test_loop(state);

            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let snap = world.metrics.snapshot();
                    if snap.checkpoint_async_failed >= 1 && snap.checkpoint_async_completed >= 1 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("failed async checkpoint must automatically retry and succeed");

            let saved = roles.get(role_id).await.unwrap().unwrap();
            assert_eq!(
                (saved.pos_x, saved.pos_y, saved.pos_z, saved.face),
                (55.0, 2.0, 66.0, 180.0)
            );
            world.shutdown().await;
        }

        // Phase 2: shutdown must wait for in-flight async checkpoints to drain before exiting.
        {
            let (root, roles, data) = crate::tests::checkpoint_fixture();
            let _cleanup = crate::tests::TestRoot(root);
            let (mut state, _writer) = crate::tests::checkpoint_state(roles.clone(), data).await;
            state.config.tick_ms = 10;
            state.config.position_save_interval = Duration::from_millis(1);
            let (gated, mut started_rx, release_tx) =
                GatedCheckpointStore::new(Some(roles.clone()), false);
            state.stores.checkpoints = gated;
            let role_id = {
                let role = state.sessions.get_mut(&1).unwrap().role.as_mut().unwrap();
                role.pos = [77.0, 2.0, 88.0];
                role.face = 270.0;
                mark_checkpoint_dirty(role);
                role.row.id
            };
            let world = start_test_loop(state);

            tokio::time::timeout(
                Duration::from_secs(2),
                started_rx.wait_for(|count| *count >= 1),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(world.metrics.snapshot().checkpoint_in_flight, 1);

            let shutdown_task = tokio::spawn({
                let world = world.clone();
                async move { world.shutdown_with_drain(Duration::ZERO).await }
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(
                !shutdown_task.is_finished(),
                "shutdown must not complete while an async checkpoint is still in flight"
            );

            let _ = release_tx.send(true);
            tokio::time::timeout(Duration::from_secs(2), shutdown_task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();

            let snap = world.metrics.snapshot();
            assert_eq!(snap.checkpoint_in_flight, 0);
            assert!(snap.checkpoint_async_completed >= 1);
            let saved = roles.get(role_id).await.unwrap().unwrap();
            assert_eq!(
                (saved.pos_x, saved.pos_y, saved.pos_z, saved.face),
                (77.0, 2.0, 88.0, 270.0)
            );
        }
    }
}
