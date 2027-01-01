//! PX2: migration 8 (`project_owned_names`). The uniqueness moves from the
//! name alone to (owner, name), the class CHECK stops reading the class off
//! the `local/` prefix, aliases gain an owner, and `project_write` is re-keyed
//! from the project's name to its id (ADR-1781).

mod support;
use support::*;

use sqlx::Row;
use yadgar_project_db::schema;
use yadgar_store::migrate::Migration;

const DOCS_ID: &str = "yadgar:project:0192f3a4-0000-7000-8000-00000000d0c5";

async fn show_create(w: &World, table: &str) -> String {
    // AUDIT: `table` is a literal in this file.
    sqlx::query(sqlx::AssertSqlSafe(format!("SHOW CREATE TABLE {table}")))
        .fetch_one(&w.pool)
        .await
        .expect("show create")
        .try_get::<String, _>(1)
        .expect("ddl")
}

/// This release's migrations 1-7, the store as v0.10.x left it.
fn through_7() -> Vec<Migration> {
    schema::migrations()
        .expect("set")
        .pending_after(0)
        .filter(|m| m.version <= 7)
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_fresh_store_has_owned_name_uniqueness_and_the_new_checks() {
    let w = World::fresh("project_db_px2_m8_fresh").await;
    let ddl = show_create(&w, "project").await;
    assert!(
        ddl.contains("UNIQUE KEY `uq_project_owner_path` (`owner_key`,`path`)"),
        "{ddl}"
    );
    assert!(ddl.contains("CONSTRAINT `ck_project_class`"), "{ddl}");
    assert!(ddl.contains("CONSTRAINT `ck_project_local_owned`"), "{ddl}");
    assert!(!ddl.contains("uq_project_path"), "{ddl}");
    assert!(!ddl.contains("ck_project_class_path"), "{ddl}");
    let alias = show_create(&w, "project_alias").await;
    assert!(
        alias.contains("PRIMARY KEY (`owner_key`,`alias_path`)"),
        "{alias}"
    );
    // ADR-1758: an owner key compares byte-exactly, in both tables. A fresh
    // store is at head, where migration 10 (ADR-1808) moved both from
    // `utf8mb4_bin` to `utf8mb4_nopad_bin`.
    assert!(
        ddl.contains(
            "`owner_key` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_nopad_bin GENERATED ALWAYS"
        ),
        "{ddl}"
    );
    assert!(
        alias.contains(
            "`owner_key` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_nopad_bin NOT NULL,"
        ),
        "no DEFAULT: an alias insert naming no owner is refused, never put in the org partition: \
         {alias}"
    );
}

#[tokio::test]
async fn a_local_name_without_an_owner_is_refused_by_the_engine() {
    let w = World::fresh("project_db_px2_m8_local_owned").await;
    let err = w
        .insert_class_row("local/notes", Some(FIXTURE_REPO), None)
        .await
        .expect_err("a local name is always owned");
    assert!(err.to_string().contains("ck_project_local_owned"), "{err}");
    w.insert_class_row("acme/tool", None, Some(U1))
        .await
        .expect("a repo name may be owned now");
}

#[tokio::test]
async fn two_org_rows_never_share_a_name() {
    let w = World::fresh("project_db_px2_m8_org_unique").await;
    w.insert_class_row("acme/x", Some(FIXTURE_REPO), None)
        .await
        .expect("first");
    // The id differs (the fixture derives it from the path), the name folds.
    let err = sqlx::query(
        "INSERT INTO project (id, version, path, display_name, status, source_repo, \
         owner_user_id, visibility, created_by, updated_by) \
         VALUES ('yadgar:project:other', 1, 'ACME/x', '', 1, 'r', NULL, 3, ?, ?)",
    )
    .bind(U1)
    .bind(U1)
    .execute(&w.pool)
    .await
    .expect_err("an org name is unique among org rows");
    assert!(err.to_string().contains("uq_project_owner_path"), "{err}");
}

#[tokio::test]
async fn a_write_claim_keyed_by_a_name_is_keyed_by_the_id_after_migration_8() {
    let name = "project_db_px2_m8_rekey";
    let pool = World::history_only(name, through_7()).await;
    sqlx::query(
        "INSERT INTO project (id, version, path, display_name, status, source_repo, \
         owner_user_id, visibility, created_by, updated_by) \
         VALUES (?, 1, 'yadgarhq/docs', 'docs', 1, 'yadgarhq/argocd', NULL, 3, ?, ?)",
    )
    .bind(DOCS_ID)
    .bind(SEEDER)
    .bind(SEEDER)
    .execute(&pool)
    .await
    .expect("org row");
    for (project, key) in [("yadgarhq/docs", "k1"), ("", "k2"), ("gone/project", "k3")] {
        sqlx::query(
            "INSERT INTO project_write (project_id, user_id, idem_key, rpc, response, \
             request_fingerprint) VALUES (?, ?, ?, 'RegisterProject', '', ?)",
        )
        .bind(project)
        .bind(U1)
        .bind(key)
        .bind([0u8; 32].as_slice())
        .execute(&pool)
        .await
        .expect("claim");
    }
    // Through 8 only: the re-run below forgets 8, and a store that has applied
    // a later migration (B2's 9) refuses to apply an earlier one again.
    let set = yadgar_store::migrate::MigrationSet::new(
        schema::migrations()
            .expect("set")
            .pending_after(0)
            .filter(|m| m.version <= 8)
            .cloned()
            .collect(),
    )
    .expect("set through 8");
    World::apply(&pool, &set).await.expect("migration 8");

    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT idem_key, project_id FROM project_write ORDER BY idem_key")
            .fetch_all(&pool)
            .await
            .expect("claims");
    assert_eq!(
        rows,
        vec![
            ("k1".to_string(), DOCS_ID.to_string()),
            ("k2".to_string(), String::new()),
        ],
        "the name became the id, an empty scope stayed, an unknown name was a finished replay"
    );

    // A re-run after a partial failure (DDL is not transactional): the ledger
    // row is gone, the next boot runs all of migration 8 again, and the
    // rewritten claim survives.
    sqlx::query("DELETE FROM yadgar_schema_migrations WHERE version = 8")
        .execute(&pool)
        .await
        .expect("forget 8");
    World::apply(&pool, &set).await.expect("migration 8 again");
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_write WHERE project_id = ?")
        .bind(DOCS_ID)
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(kept, 1);
}

#[tokio::test]
async fn an_alias_takes_its_rows_owner() {
    let name = "project_db_px2_m8_alias_owner";
    let pool = World::history_only(name, through_7()).await;
    sqlx::query(
        "INSERT INTO project (id, version, path, display_name, status, source_repo, \
         owner_user_id, visibility, created_by, updated_by) \
         VALUES ('yadgar:project:owned', 1, 'local/x', 'x', 1, NULL, ?, 1, ?, ?)",
    )
    .bind(U1)
    .bind(U1)
    .bind(U1)
    .execute(&pool)
    .await
    .expect("owned row");
    sqlx::query("INSERT INTO project_alias (alias_path, project_id) VALUES ('local/y', 'yadgar:project:owned')")
        .execute(&pool)
        .await
        .expect("alias");
    World::apply(&pool, &schema::migrations().expect("set"))
        .await
        .expect("migration 8");
    let owner: String =
        sqlx::query_scalar("SELECT owner_key FROM project_alias WHERE alias_path = 'local/y'")
            .fetch_one(&pool)
            .await
            .expect("owner_key");
    assert_eq!(owner, U1);
    let refused = sqlx::query(
        "INSERT INTO project_alias (alias_path, project_id) VALUES ('local/z', 'yadgar:project:owned')",
    )
    .execute(&pool)
    .await;
    assert!(
        refused.is_err(),
        "an alias with no owner_key is refused, not defaulted to ''"
    );
}
