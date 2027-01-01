//! Stage 4 red 8 (`plans/team-access.md`): adding `project_grant` leaves every
//! earlier migration byte for byte as it shipped. A deployed store has already
//! applied migrations 1-6; an edit to one of them reaches no such store and
//! splits the schema between fresh and upgraded installs (the v0.7.0 failure
//! `tests/upgrade.rs` records).
//!
//! The digests are of each migration's SQL as `origin/main` carried it at
//! cbb262c, before stage 4. They are literals, never derived at run time.

mod support;

use sha2::{Digest, Sha256};
use yadgar_project_db::schema;

const FROZEN: [(u64, &str, &str); 10] = [
    (
        1,
        "create_project",
        "1ed1e38dcedde202c5ec8bd106fef46956b6f1c2516a3e00c3e6f49ad24cb182",
    ),
    (
        2,
        "project_alias",
        "80ebb1002b92f3ef2f322aa1fd410739f29e5c58afa8b7a2289fc9b6c0dbc4cb",
    ),
    (
        3,
        "project_write_idempotency",
        "37f96261d2da1ba798aa2ac1f2fd7885ccb7b26768ed1089958fc05e62415ed7",
    ),
    (
        4,
        "pin_the_path_collation",
        "7d7c1c7693303f5bf4bf9edfea6d03d0ec53b4141f0f1bf0053d03d7b7610362",
    ),
    (
        5,
        "project_sync_lock",
        "12a18dd81053d356d53a94c194aeb4d248296b3335b05c3315635125ad9a2597",
    ),
    (
        6,
        "project_class_columns",
        "809bdb9c6917782867e512132146b0fcc917c7ad8eafe6e39d11d8bdf32728a7",
    ),
    // PX2 (yaadgaar #1074): migration 7 as origin/main carried it at 9cd03c4.
    (
        7,
        "project_grant",
        "c4018e14fcba2bbee942ed851cd2bf0f5a34dc3cdc4cdfa6f4a721049678dac3",
    ),
    // Stage B2 (yaadgaar #917): migration 8 as origin/main carried it at
    // 2e26c3a (v0.11.6), frozen before migration 9 is added.
    (
        8,
        "project_owned_names",
        "4eadda5c920c6a5f1d9a9466fdfc0743a18fc3dab257c5dae3885ea89afdc2ab",
    ),
    // Stage B2: the claim sweep's index (ADR-1841). argocd E4 class B
    // (non-unique `CREATE INDEX`).
    (
        9,
        "project_write_created_index",
        "3ca2f5aa6092fad5b9c8fc46d8293b3116d908a6af8d98a8020acdacd5738e1e",
    ),
    // yaadgaar #1490 (ADR-1808): ids and claim keys move to
    // utf8mb4_nopad_bin. argocd E4 holds it (MODIFY, multi-statement).
    (
        10,
        "exact_ids_and_claim_keys",
        "066c3156f33cbacff20427dd87115c6bb4f287846084075eafd8f467c0e0115f",
    ),
];

fn hex(sql: &str) -> String {
    Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn red_08_every_earlier_migration_is_unchanged() {
    let set = schema::migrations().expect("set");
    let all: Vec<_> = set.pending_after(0).collect();
    for (version, name, digest) in FROZEN {
        let m = all
            .iter()
            .find(|m| m.version == version)
            .unwrap_or_else(|| panic!("migration {version} is gone"));
        assert_eq!(m.name, name, "migration {version} was renamed");
        assert_eq!(
            hex(&m.sql),
            digest,
            "migration {version} ({name}) was edited"
        );
    }
}

#[test]
fn migration_9_is_the_claim_index() {
    let set = schema::migrations().expect("set");
    let all: Vec<_> = set.pending_after(8).collect();
    assert_eq!(all[0].version, 9);
    assert_eq!(all[0].name, "project_write_created_index");
    assert_eq!(
        all[0].sql,
        "CREATE INDEX IF NOT EXISTS ix_project_write_created ON project_write (created_at)"
    );
}

/// A new migration is added to [`FROZEN`] deliberately, with its digest, in
/// the PR that adds it. Forgetting to is the failure this assertion names.
#[test]
fn migration_10_is_the_last() {
    let set = schema::migrations().expect("set");
    assert_eq!(set.versions(), vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let expected: Vec<u64> = FROZEN.iter().map(|(v, _, _)| *v).collect();
    assert_eq!(set.versions(), expected);
}

/// Given a fresh database, migration 9 leaves `ix_project_write_created` on
/// `project_write.created_at` (plan B2, criterion 1).
#[tokio::test]
async fn a_fresh_store_has_the_claim_index() {
    let w = support::World::fresh("project_db_b2_m9_fresh").await;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(INDEX_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR) \
         FROM information_schema.STATISTICS \
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'project_write' \
           AND INDEX_NAME = 'ix_project_write_created'",
    )
    .fetch_all(&w.pool)
    .await
    .expect("statistics");
    assert_eq!(
        rows,
        vec![(
            "ix_project_write_created".to_string(),
            "created_at".to_string()
        )]
    );
}
