mod tests {
    use super::super::*;

    #[tokio::test]
    async fn handling_time_starts_at_receipt_and_counters_balance() {
        let (root, roles, data) = super::super::tests::checkpoint_fixture();
        let _cleanup = super::super::tests::TestRoot(root);
        let message_metrics = Arc::new(ro3_metrics::MessageMetrics::default());
        let world = WorldHandle::start(
            WorldConfig::default(),
            roles.clone(),
            data,
            Arc::new(AtomicU64::new(0)),
            GateAuthRegistry::new(),
        )
        .with_message_metrics(message_metrics.clone());

        let channel = super::super::tests::test_channel().await;
        let session_id = world.next_session_id();
        let context = reconnect::ConnectionContext {
            connection_id: session_id,
            generation: channel.id(),
        };
        world
            .attach(SessionInit {
                id: session_id,
                account: "metrics-acct".into(),
                channel,
            })
            .await
            .unwrap();

        // 1. Normal path: receipt time captured before queueing flows into handlingMs.
        let receipt = Instant::now() - Duration::from_millis(5);
        world
            .message_with_receipt(context, msg_id::HEARTBEAT, Bytes::new(), receipt)
            .await
            .unwrap();

        // 2. Stage rejection path: WALK requires InWorld, so it is refused on RoleScreen.
        let refused_before = world.metrics.refused.load(Ordering::Relaxed);
        world
            .message(context, msg_id::WALK, Bytes::new())
            .await
            .unwrap();
        assert_eq!(
            world.metrics.refused.load(Ordering::Relaxed),
            refused_before + 1
        );

        // 3. Handler error path: malformed LOGIN_ROLE_CREATE fails and records failed=1.
        assert!(world
            .message(
                context,
                msg_id::LOGIN_ROLE_CREATE,
                Bytes::from_static(&[0xff, 0xff]),
            )
            .await
            .is_err());

        // 4. Unknown ID path in InWorld: create & select a real role, then send unknown ID.
        let create_req = AccountLoginCreateRoleReq {
            role_name: "MetricsHero".into(),
            sex: 1,
            area_id: 1,
            ..Default::default()
        };
        world
            .message(
                context,
                msg_id::LOGIN_ROLE_CREATE,
                Bytes::from(create_req.encode_to_vec()),
            )
            .await
            .unwrap();
        let created = roles.for_account("metrics-acct").await.unwrap();
        assert_eq!(created.len(), 1);
        let select_req = AccountLoginSelectRoleReq {
            id: created[0].id,
            ..Default::default()
        };
        world
            .message(
                context,
                msg_id::LOGIN_ROLE_SELECT,
                Bytes::from(select_req.encode_to_vec()),
            )
            .await
            .unwrap();
        let unknown_id = u32::MAX - 10;
        world
            .message(context, unknown_id, Bytes::new())
            .await
            .unwrap();

        // 5. Vanished session path: unknown ConnectionContext still balances world.messages
        //    and completes its inbound measurement once in run_loop.
        let missing_context = reconnect::ConnectionContext {
            connection_id: 99_999,
            generation: 99_999,
        };
        let vanished_id = u32::MAX - 11;
        world
            .message(missing_context, vanished_id, Bytes::new())
            .await
            .unwrap();

        world.shutdown().await;

        let snapshot = message_metrics.snapshot();
        let counts: u64 = snapshot.inbound.values().map(|entry| entry.count).sum();
        let completed: u64 = snapshot.inbound.values().map(|entry| entry.completed).sum();
        let failed: u64 = snapshot.inbound.values().map(|entry| entry.failed).sum();
        assert_eq!(counts, 7);
        assert_eq!(completed + failed, counts);
        assert_eq!(failed, 1);
        assert_eq!(completed, 6);
        assert_eq!(world.metrics.messages.load(Ordering::Relaxed), counts);

        let heartbeat = &snapshot.inbound[&msg_id::HEARTBEAT];
        assert_eq!(heartbeat.count, 1);
        assert_eq!(heartbeat.completed, 1);
        assert_eq!(heartbeat.failed, 0);
        assert_eq!(heartbeat.handling_ms.count, 1);
        assert!(
            heartbeat.handling_ms.min >= 4.0,
            "expected handlingMs to include pre-queue receipt wait, got {}",
            heartbeat.handling_ms.min
        );

        assert_eq!(snapshot.inbound[&msg_id::WALK].completed, 1);
        assert_eq!(snapshot.inbound[&msg_id::LOGIN_ROLE_CREATE].count, 2);
        assert_eq!(snapshot.inbound[&msg_id::LOGIN_ROLE_CREATE].completed, 1);
        assert_eq!(snapshot.inbound[&msg_id::LOGIN_ROLE_CREATE].failed, 1);
        assert_eq!(snapshot.inbound[&unknown_id].completed, 1);
        assert_eq!(snapshot.inbound[&vanished_id].completed, 1);
        for entry in snapshot.inbound.values() {
            assert_eq!(entry.handling_ms.count, entry.count);
            assert_eq!(entry.completed + entry.failed, entry.count);
        }
    }

    #[test]
    fn world_metrics_snapshot_tracks_ticks_and_async_checkpoints() {
        let metrics = WorldMetrics::default();
        assert!(!metrics.record_tick_duration(12, 50));
        assert!(!metrics.record_tick_duration(50, 50));
        assert!(metrics.record_tick_duration(75, 50));
        assert!(metrics.record_tick_duration(60, 50));

        metrics
            .checkpoint_async_submitted
            .store(10, Ordering::Relaxed);
        metrics
            .checkpoint_async_coalesced
            .store(3, Ordering::Relaxed);
        metrics
            .checkpoint_async_completed
            .store(8, Ordering::Relaxed);
        metrics.checkpoint_async_failed.store(1, Ordering::Relaxed);
        metrics.checkpoint_in_flight.store(1, Ordering::Relaxed);

        let snap = metrics.snapshot();
        assert_eq!(snap.ticks_total, 4);
        assert_eq!(snap.slow_ticks_total, 2);
        assert_eq!(snap.max_tick_ms, 75);
        assert_eq!(snap.slow_tick_streak, 2);
        assert_eq!(snap.slow_tick_max_streak, 2);
        assert_eq!(snap.slow_tick_alerts_total, 0);
        assert!(!snap.slow_tick_alert_active());
        assert_eq!(snap.checkpoint_async_submitted, 10);
        assert_eq!(snap.checkpoint_async_coalesced, 3);
        assert_eq!(snap.checkpoint_async_completed, 8);
        assert_eq!(snap.checkpoint_async_failed, 1);
        assert_eq!(snap.checkpoint_in_flight, 1);

        let hist = metrics.tick_duration_snapshot();
        assert_eq!(hist.count, 4);
        assert_eq!(hist.min, 12.0);
        assert_eq!(hist.max, 75.0);
        assert_eq!(hist.sum, 197.0);
        assert_eq!(hist.p50, 50.0);
        assert_eq!(hist.p99, 75.0);
        assert_eq!(hist.buckets.len(), 36);
        assert_eq!(hist.buckets.iter().sum::<u64>(), 4);
    }

    #[test]
    fn walk_refusal_counters_separate_enforced_and_log_only() {
        let metrics = WorldMetrics::default();
        metrics.record_walk_refusal(WalkRefusal::NotANumber, true);
        metrics.record_walk_refusal(WalkRefusal::UnwalkableCell, true);
        metrics.record_walk_refusal(WalkRefusal::Blocked, false);
        metrics.record_walk_refusal(WalkRefusal::DetourTooLong, true);
        metrics.record_walk_refusal(WalkRefusal::TooFast, false);
        metrics.record_walk_refusal(WalkRefusal::TooFast, true);

        let snap = metrics.snapshot();
        assert_eq!(snap.walk_refused, 4);
        assert_eq!(snap.walk_refused_log_only, 2);
        assert_eq!(snap.walk_refused_nan, 1);
        assert_eq!(snap.walk_refused_unwalkable, 1);
        assert_eq!(snap.walk_refused_blocked, 1);
        assert_eq!(snap.walk_refused_detour_too_long, 1);
        assert_eq!(snap.walk_refused_too_fast, 2);
        assert_eq!(
            snap.walk_refused_nan
                + snap.walk_refused_unwalkable
                + snap.walk_refused_blocked
                + snap.walk_refused_detour_too_long
                + snap.walk_refused_too_fast,
            snap.walk_refused + snap.walk_refused_log_only
        );
    }

    #[test]
    fn slow_tick_streak_resets_and_alerts_respect_cooldown() {
        let metrics = WorldMetrics::default();

        // Below threshold: no alert.
        for expected_streak in 1..SLOW_TICK_ALERT_STREAK {
            let outcome = metrics.record_tick_duration_outcome(80, 50);
            assert!(outcome.slow);
            assert!(!outcome.alert_triggered);
            assert_eq!(outcome.slow_streak, expected_streak);
        }
        assert!(!metrics.snapshot().slow_tick_alert_active());

        // Threshold crossing triggers the first alert (at tick 5).
        let crossed = metrics.record_tick_duration_outcome(80, 50);
        assert_eq!(
            crossed,
            TickDurationOutcome {
                slow: true,
                alert_triggered: true,
                slow_streak: SLOW_TICK_ALERT_STREAK,
            }
        );
        assert!(metrics.snapshot().slow_tick_alert_active());
        assert_eq!(metrics.snapshot().slow_tick_alerts_total, 1);

        // Staying slow during cooldown suppresses duplicate alerts.
        for _ in 1..SLOW_TICK_ALERT_COOLDOWN_TICKS {
            let outcome = metrics.record_tick_duration_outcome(90, 50);
            assert!(outcome.slow);
            assert!(!outcome.alert_triggered);
        }

        // Next slow tick after cooldown expires triggers the second alert.
        let second = metrics.record_tick_duration_outcome(95, 50);
        assert!(second.slow);
        assert!(second.alert_triggered);
        assert_eq!(metrics.snapshot().slow_tick_alerts_total, 2);
        let peak = second.slow_streak;
        assert_eq!(metrics.snapshot().slow_tick_max_streak, peak);

        // A healthy tick resets active streak while preserving max streak and total alerts.
        let recovered = metrics.record_tick_duration_outcome(10, 50);
        assert_eq!(
            recovered,
            TickDurationOutcome {
                slow: false,
                alert_triggered: false,
                slow_streak: 0,
            }
        );
        let snap = metrics.snapshot();
        assert_eq!(snap.slow_tick_streak, 0);
        assert_eq!(snap.slow_tick_max_streak, peak);
        assert_eq!(snap.slow_tick_alerts_total, 2);
        assert!(!snap.slow_tick_alert_active());

        // Anti-flapping: crossing the streak again inside the cooldown window does not re-alert.
        for _ in 0..SLOW_TICK_ALERT_STREAK {
            let outcome = metrics.record_tick_duration_outcome(80, 50);
            assert!(!outcome.alert_triggered);
        }
        assert!(metrics.snapshot().slow_tick_alert_active());
        assert_eq!(metrics.snapshot().slow_tick_alerts_total, 2);
        assert_eq!(metrics.snapshot().slow_tick_max_streak, peak);
    }

    #[test]
    fn abnormal_movement_and_gate_abuse_counters_snapshot() {
        let metrics = WorldMetrics::default();
        metrics
            .walk_dropped_dead_or_frozen
            .fetch_add(3, Ordering::Relaxed);
        metrics
            .walk_dropped_carry_predated
            .fetch_add(4, Ordering::Relaxed);
        metrics
            .gate_unencrypted_connect_refused
            .fetch_add(1, Ordering::Relaxed);
        metrics
            .gate_invalid_sign_refused
            .fetch_add(2, Ordering::Relaxed);
        metrics
            .gate_switch_account_mismatch
            .fetch_add(5, Ordering::Relaxed);
        metrics
            .gate_reconnect_rate_limited
            .fetch_add(6, Ordering::Relaxed);
        metrics
            .gate_reconnect_refused
            .fetch_add(7, Ordering::Relaxed);
        metrics.gate_ip_conn_limited.fetch_add(8, Ordering::Relaxed);

        let snap = metrics.snapshot();
        assert_eq!(snap.walk_dropped_dead_or_frozen, 3);
        assert_eq!(snap.walk_dropped_carry_predated, 4);
        assert_eq!(snap.gate_unencrypted_connect_refused, 1);
        assert_eq!(snap.gate_invalid_sign_refused, 2);
        assert_eq!(snap.gate_switch_account_mismatch, 5);
        assert_eq!(snap.gate_reconnect_rate_limited, 6);
        assert_eq!(snap.gate_reconnect_refused, 7);
        assert_eq!(snap.gate_ip_conn_limited, 8);
    }

    #[test]
    fn action_and_ride_refusal_counters_snapshot() {
        let metrics = WorldMetrics::default();
        metrics
            .skill_cast_cooldown_refused
            .fetch_add(2, Ordering::Relaxed);
        metrics
            .ride_invalid_face_refused
            .fetch_add(3, Ordering::Relaxed);
        metrics
            .vehicle_out_of_range_refused
            .fetch_add(4, Ordering::Relaxed);

        let snap = metrics.snapshot();
        assert_eq!(snap.skill_cast_cooldown_refused, 2);
        assert_eq!(snap.ride_invalid_face_refused, 3);
        assert_eq!(snap.vehicle_out_of_range_refused, 4);
    }
}
