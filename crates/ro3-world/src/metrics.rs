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
        assert_eq!(snap.checkpoint_async_submitted, 10);
        assert_eq!(snap.checkpoint_async_coalesced, 3);
        assert_eq!(snap.checkpoint_async_completed, 8);
        assert_eq!(snap.checkpoint_async_failed, 1);
        assert_eq!(snap.checkpoint_in_flight, 1);
    }
}
