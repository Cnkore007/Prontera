use super::*;
use crate::roles::{NewRole, RoleStore, Spawn};
use crate::social_growth::{SocialStore, TavernCommit};
use prost::Message;
use std::collections::BTreeMap;
use std::sync::Arc;

fn receipt(role_id: i64) -> EconomyCommit {
    EconomyCommit {
        operation_id: format!("reward-test-{role_id}"),
        actor_account: "reward-test".into(),
        actor_role: role_id,
        command_kind: "test".into(),
        request_fingerprint: "test".into(),
        source_key: format!("reward-test-{role_id}"),
        intent_hash: "test".into(),
        intent_payload: Vec::new(),
        outcome: Vec::new(),
        child_receipts: Vec::new(),
        before_revisions: "0".into(),
        after_revisions: "1".into(),
        leg_count: 1,
        effective_utc_ms: 0,
    }
}

fn replay_receipt(role_id: i64) -> EconomyCommit {
    let mut receipt = receipt(role_id);
    receipt.operation_id.push_str("-replay");
    receipt.source_key.push_str("-replay");
    receipt
}

#[tokio::test]
async fn social_rewards_stack_split_and_mail_exact_equipment_instances() {
    let root = std::env::temp_dir().join(format!(
        "ro3-social-rewards-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let db = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
    let roles = RoleStore::new(db.clone(), 1);
    let role = roles
        .create(NewRole {
            account: "reward-test",
            area: 1,
            name: "RewardTest",
            sex: 1,
            career: 1000,
            hair: 1,
            spawn: Spawn::default(),
        })
        .await
        .unwrap();
    let store = SocialStore::new(db.clone());
    store
        .commit_tavern(TavernCommit {
            role_id: role.id,
            expected_revision: 0,
            state: Vec::new(),
            costs: Vec::new(),
            grants: Vec::new(),
            stackable_grants: Vec::new(),
            grant_items: Vec::new(),
            reward_items: Default::default(),
            stack_limit: 99,
            receipt: None,
        })
        .await
        .unwrap();
    let first = ItemRow {
        guid: 1,
        entry: 9001,
        stack: 90,
        pack: 1,
        sort: 1,
        expire_tm: 0,
        is_locked: false,
        bind_type: 0,
        bind_expire: 0,
        grid: 0,
        attrs: Default::default(),
        enchantments: Default::default(),
    };
    let mut items = vec![first];
    for guid in 2..=2 {
        let mut item = items[0].clone();
        item.guid = guid;
        item.entry = 9002;
        item.stack = 1;
        item.sort = guid;
        items.push(item);
    }
    roles.save_bag(role.id, items, Vec::new()).await.unwrap();
    let relation = ro3_proto::romsg::DbAdventureGroupRelationData {
        adventure_group_id: 77,
        ..Default::default()
    }
    .encode_to_vec();
    let equipment = ItemRow {
        guid: 0,
        entry: 9100,
        stack: 1,
        pack: 2,
        sort: 0,
        expire_tm: 0,
        is_locked: false,
        bind_type: 0,
        bind_expire: 0,
        grid: 0,
        attrs: BTreeMap::from([(3, 1), (30, 101), (60, 17)]),
        enchantments: Default::default(),
    };
    store
        .claim_group_reward(
            role.id,
            1,
            relation.clone(),
            RewardItems {
                currency: vec![(3, 25)],
                stackable: vec![StackableGrant {
                    entry: 9001,
                    count: 25,
                    pack: 1,
                    stack_limit: 99,
                    capacity: 2,
                }],
                instances: vec![InstanceGrant {
                    item: equipment.clone(),
                    capacity: 1,
                }],
            },
            receipt(role.id),
        )
        .await
        .unwrap();
    let saved = roles.load_items(role.id).await.unwrap();
    assert_eq!(
        saved.iter().find(|item| item.entry == 9001).unwrap().stack,
        99
    );
    assert_eq!(
        saved.iter().find(|item| item.entry == 9100).unwrap().attrs,
        equipment.attrs
    );
    let mailbox = crate::mailbox::decode(Some(
        crate::social::MailboxStore::new(db.clone())
            .load(role.id)
            .await
            .unwrap()
            .unwrap(),
    ))
    .unwrap();
    let letter = mailbox
        .letters
        .iter()
        .find(|letter| {
            letter
                .attachments
                .iter()
                .any(|attachment| attachment.entry == 9001)
        })
        .unwrap();
    assert_eq!(
        letter
            .attachments
            .iter()
            .find(|attachment| attachment.entry == 9001)
            .unwrap()
            .count,
        16
    );
    assert_eq!(letter.item_snapshots[0].as_ref().unwrap().stack, 16);
    assert!(roles
        .load_currency(role.id)
        .await
        .unwrap()
        .contains(&(3, 25)));
    let reopened = Arc::new(Db::open(DbConfig::new(root.join("db.sqlite"))).unwrap());
    let reopened_roles = RoleStore::new(reopened.clone(), 1);
    let persisted = reopened_roles.load_items(role.id).await.unwrap();
    assert_eq!(
        persisted
            .iter()
            .find(|item| item.entry == 9100)
            .unwrap()
            .attrs,
        equipment.attrs
    );
    assert!(reopened_roles
        .load_currency(role.id)
        .await
        .unwrap()
        .contains(&(3, 25)));
    let before = roles.load_items(role.id).await.unwrap();
    let mail_store = crate::social::MailboxStore::new(db.clone());
    let before_mail = mail_store.load(role.id).await.unwrap();
    let before_currency = reopened_roles.load_currency(role.id).await.unwrap();
    assert!(store
        .claim_group_reward(
            role.id,
            1,
            relation,
            RewardItems::default(),
            replay_receipt(role.id)
        )
        .await
        .is_err());
    assert_eq!(roles.load_items(role.id).await.unwrap(), before);
    assert_eq!(mail_store.load(role.id).await.unwrap(), before_mail);
    assert_eq!(
        reopened_roles.load_currency(role.id).await.unwrap(),
        before_currency
    );
    let _ = std::fs::remove_dir_all(root);
}
