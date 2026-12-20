//! World-owned Battle Merit source for Micro RankService 2102.
//!
//! The epoch and every role blob are decoded from one committed SQLite snapshot.
//! A missing season or corrupt row fails the whole request closed; no row is
//! skipped and no empty board is invented.

use std::sync::Arc;

use ro3_db::{territory_season::TerritorySeasonStore, Db};
use ro3_micro::rank::{GloryRankRepository, GloryRankSource};
use ro3_net::BoxFuture;
use ro3_world::territory_season::{GloryRoleState, SeasonWorldState};

#[derive(Clone)]
pub(crate) struct WorldGloryRankRepository {
    store: TerritorySeasonStore,
}

impl WorldGloryRankRepository {
    pub(crate) fn new(db: Arc<Db>) -> Self {
        Self {
            store: TerritorySeasonStore::new(db),
        }
    }
}

impl GloryRankRepository for WorldGloryRankRepository {
    fn load(&self) -> BoxFuture<'_, Result<GloryRankSource, String>> {
        Box::pin(async move {
            let (world, roles) = self
                .store
                .load_current_snapshot()
                .await
                .map_err(|error| format!("battle glory snapshot load failed: {error}"))?;
            let world = world.ok_or("battle glory season is not initialized")?;
            let world = SeasonWorldState::decode_json(&world)
                .map_err(|error| format!("battle glory world state is corrupt: {error}"))?;
            if world.epoch.is_empty() {
                return Err("battle glory season epoch is empty".into());
            }
            let mut role_points = Vec::with_capacity(roles.len());
            for row in roles {
                if row.role_id <= 0 {
                    return Err(format!(
                        "battle glory role state has invalid role id {}",
                        row.role_id
                    ));
                }
                let state = GloryRoleState::decode_json(&row.state).map_err(|error| {
                    format!("battle glory role {} is corrupt: {error}", row.role_id)
                })?;
                role_points.push((row.role_id, state.points_for_epoch(&world.epoch)));
            }
            Ok(GloryRankSource {
                epoch: world.epoch,
                role_points,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ro3_db::DbConfig;
    use ro3_world::territory_season::BattleGloryState;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestRoot(PathBuf);
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn fixture() -> (TestRoot, WorldGloryRankRepository, TerritorySeasonStore) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = TestRoot(std::env::temp_dir().join(format!(
            "ro3-server-glory-rank-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        let db = Arc::new(Db::open(DbConfig::new(root.0.join("prontera.db"))).unwrap());
        let store = TerritorySeasonStore::new(db.clone());
        (root, WorldGloryRankRepository::new(db), store)
    }

    #[tokio::test]
    async fn world_glory_repository_reads_current_and_archived_points() {
        let (_root, repository, store) = fixture().await;
        store
            .save_world(None, SeasonWorldState::new("s2").encode_json().unwrap())
            .await
            .unwrap();
        let mut current = GloryRoleState::new("s2");
        current.glory = BattleGloryState {
            epoch: "s2".into(),
            points: 10,
            ..BattleGloryState::default()
        };
        let mut archived = GloryRoleState::new("s1");
        archived.glory = BattleGloryState {
            epoch: "s1".into(),
            points: 5,
            ..BattleGloryState::default()
        };
        archived.glory_seasons.insert(
            "s2".into(),
            BattleGloryState {
                epoch: "s2".into(),
                points: 20,
                ..BattleGloryState::default()
            },
        );
        store
            .save_role(1, None, current.encode_json().unwrap())
            .await
            .unwrap();
        store
            .save_role(2, None, archived.encode_json().unwrap())
            .await
            .unwrap();
        let source = repository.load().await.unwrap();
        assert_eq!(source.epoch, "s2");
        assert_eq!(source.role_points, vec![(1, 10), (2, 20)]);
    }

    #[tokio::test]
    async fn world_glory_repository_fails_closed_on_missing_or_corrupt_state() {
        let (_root, repository, store) = fixture().await;
        assert!(repository.load().await.is_err());
        store
            .save_world(None, SeasonWorldState::new("s1").encode_json().unwrap())
            .await
            .unwrap();
        store.save_role(1, None, b"{broken".to_vec()).await.unwrap();
        assert!(repository.load().await.is_err());
    }
}
