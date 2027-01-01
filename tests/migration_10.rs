//! Migration 10: ids and claim keys compare byte for byte (yaadgaar #1490,
//! ADR-1808; the same class as task-db #1489).
//!
//! Before it, the id and claim-key columns took the server default collation,
//! `utf8mb4_uca1400_ai_ci`, and the two `owner_key` columns took `utf8mb4_bin`.
//! Both are PAD SPACE, and the default also folds case, so `'k'` and `'k '`
//! were one claim key, and an id in another case, or with a trailing space,
//! matched the stored row.
//!
//! Each behaviour test goes through the service, against a database the whole
//! set built. The shape test reads `information_schema`, so it also proves
//! that type, nullability, default and the generated expression survived the
//! MODIFY. The upgrade tests build at 9, write rows, and run the ordinary
//! `apply` over them.

mod support;
use support::*;

use tonic::Code;
use yadgar_project_db::pb::yadgar::project::v1::RegisterProjectResponse;
use yadgar_project_db::schema;
use yadgar_store::migrate::Migration;

/// Two private paths under one scope project, so the claim key is the only
/// thing that differs between the two registrations.
const P: &str = "local/alpha";
const Q: &str = "local/bravo";

/// `(table, column, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT)` for every
/// column migration 10 moves. `COLUMN_DEFAULT` is as MariaDB 11.8 reports it:
/// `Some("NULL")` for a nullable column with no stated default, `None` for a
/// NOT NULL column with none.
const MOVED: [(&str, &str, &str, &str, Option<&str>); 12] = [
    ("project", "id", "varchar(96)", "NO", None),
    (
        "project",
        "owner_user_id",
        "varchar(64)",
        "YES",
        Some("NULL"),
    ),
    ("project", "owner_key", "varchar(64)", "YES", Some("NULL")),
    ("project", "created_by", "varchar(64)", "NO", None),
    ("project", "updated_by", "varchar(64)", "NO", None),
    ("project_alias", "owner_key", "varchar(64)", "NO", None),
    ("project_alias", "project_id", "varchar(96)", "NO", None),
    ("project_write", "project_id", "varchar(255)", "NO", None),
    ("project_write", "user_id", "varchar(64)", "NO", None),
    ("project_write", "idem_key", "varchar(255)", "NO", None),
    ("project_grant", "project_id", "varchar(96)", "NO", None),
    ("project_grant", "team_id", "varchar(96)", "NO", None),
];

/// `RegisterProject` of `path` as [`U1`] under `key`, with the Scope naming
/// `scope_project` rather than the path the fixture would put there.
async fn register_under(
    w: &World,
    scope_project: &str,
    path: &str,
    key: &str,
) -> Result<RegisterProjectResponse, tonic::Status> {
    let mut req = w.registration(path, path, U1, Some(key), "");
    req.scope = w.scope(scope_project, U1);
    w.db.register_as(
        Some(yadgar_project_db::service::REGISTER_CALLER),
        req,
        yadgar_dial::Deadline::none(),
    )
    .await
}

fn id_of(r: RegisterProjectResponse) -> String {
    r.meta.expect("meta").id
}

async fn claim_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM project_write")
        .fetch_one(&w.pool)
        .await
        .expect("claims")
}

/// `k` and `k ` are two claims. Under PAD SPACE the second registration was
/// the first key's claim with another request, and was refused.
#[tokio::test]
async fn keys_differing_by_a_trailing_space_are_distinct_claims() {
    let w = World::fresh("project_db_m10_idem_space").await;

    let first = id_of(
        register_under(&w, P, P, "k")
            .await
            .expect("register under k"),
    );
    let second = id_of(
        register_under(&w, P, Q, "k ")
            .await
            .expect("'k ' is its own claim, not k's with another request"),
    );
    assert_ne!(first, second, "two keys, two projects");

    let again_first = id_of(register_under(&w, P, P, "k").await.expect("replay k"));
    let again_second = id_of(
        register_under(&w, P, Q, "k ")
            .await
            .expect("replay k-space"),
    );
    assert_eq!(again_first, first, "'k' replays its own answer");
    assert_eq!(again_second, second, "'k ' replays its own answer");
    assert_eq!(claim_count(&w).await, 2, "two keys, two claims");
}

/// A Scope project in another case, or with a trailing space, is another
/// claim's project. Under the default collation each was the first claim.
#[tokio::test]
async fn a_scope_project_in_another_case_or_with_a_trailing_space_is_another_claim() {
    let w = World::fresh("project_db_m10_idem_scope").await;
    register_under(&w, P, P, "k")
        .await
        .expect("register under P");

    register_under(&w, &P.to_uppercase(), Q, "k")
        .await
        .expect("an upper-case scope project is another claim");
    register_under(&w, &format!("{P} "), "local/charlie", "k")
        .await
        .expect("a trailing-space scope project is another claim");
    assert_eq!(
        claim_count(&w).await,
        3,
        "three scope projects, three claims"
    );
}

/// An alias whose `project_id` is the project's id with a trailing space
/// names no project, so the former path resolves nothing.
#[tokio::test]
async fn an_alias_naming_the_id_with_a_trailing_space_resolves_nothing() {
    let w = World::fresh("project_db_m10_alias_space").await;
    let id = w.register(B).await;
    w.seed_alias(A, &format!("{id} ")).await;

    let refused = w
        .resolve(A)
        .await
        .expect_err("a trailing-space id is another id");
    assert_eq!(refused.code(), Code::NotFound, "{refused:?}");
}

/// An alias whose `project_id` is the project's id in another case names no
/// project. Only the UUID is upper-cased, so the id stays a well-formed URN
/// and nothing but the collation decides the answer.
#[tokio::test]
async fn an_alias_naming_the_id_in_another_case_resolves_nothing() {
    let w = World::fresh("project_db_m10_alias_case").await;
    let id = w.register(B).await;
    let uuid = id.strip_prefix("yadgar:project:").expect("a project URN");
    let upper = format!("yadgar:project:{}", uuid.to_uppercase());
    assert_ne!(upper, id, "the UUID holds hex letters to upper-case");
    w.seed_alias(A, &upper).await;

    let refused = w
        .resolve(A)
        .await
        .expect_err("an id in another case is another id");
    assert_eq!(refused.code(), Code::NotFound, "{refused:?}");
}

/// The column itself: a stored id read back with a trailing space, or in
/// another case, finds no row.
#[tokio::test]
async fn a_variant_id_does_not_match_the_stored_row() {
    let w = World::fresh("project_db_m10_id").await;
    let id = w.register(B).await;
    for variant in [id.clone(), format!("{id} "), id.to_uppercase()] {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project WHERE id = ?")
            .bind(&variant)
            .fetch_one(&w.pool)
            .await
            .expect("count");
        assert_eq!(n, i64::from(variant == id), "{variant:?}");
    }
}

/// Every moved column is `utf8mb4` / `utf8mb4_nopad_bin`, and keeps the type,
/// nullability and default migrations 1-8 gave it. `project.owner_key` stays
/// a STORED column generated from the owner.
#[tokio::test]
async fn every_id_and_key_column_is_nopad_bin_with_its_shape_kept() {
    let w = World::fresh("project_db_m10_shape").await;
    for (table, column, ty, nullable, default) in MOVED {
        let row: (String, String, String, String, Option<String>) = sqlx::query_as(
            "SELECT CHARACTER_SET_NAME, COLLATION_NAME, COLUMN_TYPE, IS_NULLABLE,
                    COLUMN_DEFAULT
               FROM information_schema.COLUMNS
              WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = ?",
        )
        .bind(table)
        .bind(column)
        .fetch_one(&w.pool)
        .await
        .unwrap_or_else(|e| panic!("{table}.{column}: {e}"));
        assert_eq!(row.0, "utf8mb4", "{table}.{column} character set");
        assert_eq!(row.1, "utf8mb4_nopad_bin", "{table}.{column} collation");
        assert_eq!(row.2, ty, "{table}.{column} type");
        assert_eq!(row.3, nullable, "{table}.{column} nullability");
        assert_eq!(row.4.as_deref(), default, "{table}.{column} default");
    }
    let generated: (String, String, String) = sqlx::query_as(
        "SELECT IS_GENERATED, CAST(GENERATION_EXPRESSION AS CHAR), EXTRA
           FROM information_schema.COLUMNS
          WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'project'
            AND COLUMN_NAME = 'owner_key'",
    )
    .fetch_one(&w.pool)
    .await
    .expect("owner_key");
    assert_eq!(generated.0, "ALWAYS");
    assert_eq!(generated.1, "ifnull(`owner_user_id`,'')");
    assert_eq!(generated.2, "STORED GENERATED");
}

/// This release's migrations 1-9, the store as the previous release left it.
fn through_9() -> Vec<Migration> {
    schema::migrations()
        .expect("set")
        .pending_after(0)
        .filter(|m| m.version <= 9)
        .cloned()
        .collect()
}

async fn full_set_over(
    pool: &sqlx::MySqlPool,
) -> Result<u64, yadgar_store::migrate::MigrationError> {
    World::apply(pool, &schema::migrations().expect("set")).await
}

async fn ledger_head(pool: &sqlx::MySqlPool) -> u64 {
    sqlx::query_scalar("SELECT CAST(MAX(version) AS UNSIGNED) FROM yadgar_schema_migrations")
        .fetch_one(pool)
        .await
        .expect("ledger")
}

const ORG_ID: &str = "yadgar:project:0192f3a4-0000-7000-8000-0000000000a1";
const OWNED_ID: &str = "yadgar:project:0192f3a4-0000-7000-8000-0000000000b2";

/// An org row, an owned row, an alias, a grant and a claim, as a store at 9
/// holds them.
async fn seed_at_9(pool: &sqlx::MySqlPool, grant_project_id: &str) {
    for stmt in [
        format!(
            "INSERT INTO project (id, version, path, display_name, status, source_repo,
               owner_user_id, visibility, created_by, updated_by)
             VALUES ('{ORG_ID}', 1, 'acme/tool', 'tool', 1, 'acme/seed', NULL, 3,
                     '{U1}', '{U1}')"
        ),
        format!(
            "INSERT INTO project (id, version, path, display_name, status, source_repo,
               owner_user_id, visibility, created_by, updated_by)
             VALUES ('{OWNED_ID}', 1, 'local/notes', 'notes', 1, NULL, '{U1}', 1,
                     '{U1}', '{U1}')"
        ),
        format!(
            "INSERT INTO project_alias (owner_key, alias_path, project_id)
             VALUES ('{U1}', 'local/old-notes', '{OWNED_ID}')"
        ),
        format!(
            "INSERT INTO project_grant (project_id, team_id, level)
             VALUES ('{grant_project_id}', 'yadgar:team:core', 1)"
        ),
        format!(
            "INSERT INTO project_write (project_id, user_id, idem_key, rpc, response,
               request_fingerprint)
             VALUES ('{OWNED_ID}', '{U1}', 'k', 'RegisterProject', '', REPEAT('\\0', 32))"
        ),
    ] {
        // AUDIT: every value is a literal in this file.
        sqlx::raw_sql(sqlx::AssertSqlSafe(stmt))
            .execute(pool)
            .await
            .expect("seed at 9");
    }
}

async fn count(pool: &sqlx::MySqlPool, table: &str) -> i64 {
    // AUDIT: `table` is a literal in this file.
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .expect("count")
}

/// Over a database at 9 that holds rows, migration 10 applies, keeps every
/// row, and keeps every CHECK, the grant foreign key (cascade included) and
/// the owned-name UNIQUE.
#[tokio::test]
async fn migration_10_keeps_the_rows_and_the_constraints() {
    let name = "project_db_m10_upgrade";
    let pool = World::history_only(name, through_9()).await;
    seed_at_9(&pool, ORG_ID).await;

    assert_eq!(full_set_over(&pool).await.expect("migrate"), 10);
    assert_eq!(ledger_head(&pool).await, 10);

    for (table, n) in [
        ("project", 2),
        ("project_alias", 1),
        ("project_grant", 1),
        ("project_write", 1),
    ] {
        assert_eq!(count(&pool, table).await, n, "{table} keeps its rows");
    }
    let checks: Vec<String> = sqlx::query_scalar(
        "SELECT CONSTRAINT_NAME FROM information_schema.CHECK_CONSTRAINTS
          WHERE CONSTRAINT_SCHEMA = DATABASE() ORDER BY CONSTRAINT_NAME",
    )
    .fetch_all(&pool)
    .await
    .expect("check constraints");
    for name in [
        "ck_project_class",
        "ck_project_grant_level",
        "ck_project_local_owned",
        "ck_project_sync_lock_one",
    ] {
        assert!(checks.iter().any(|c| c == name), "{name} kept: {checks:?}");
    }

    let orphan = sqlx::query(
        "INSERT INTO project_grant (project_id, team_id, level)
         VALUES ('yadgar:project:none', 'yadgar:team:core', 1)",
    )
    .execute(&pool)
    .await
    .expect_err("the foreign key refuses a grant on no project");
    assert!(
        orphan.to_string().contains("fk_project_grant_project"),
        "{orphan}"
    );

    let duplicate = sqlx::query(
        "INSERT INTO project (id, version, path, display_name, status, source_repo,
           owner_user_id, visibility, created_by, updated_by)
         VALUES ('yadgar:project:dup', 1, 'ACME/TOOL', '', 1, 'acme/seed', NULL, 3, ?, ?)",
    )
    .bind(U1)
    .bind(U1)
    .execute(&pool)
    .await
    .expect_err("an org name in another case is still the same name");
    assert!(
        duplicate.to_string().contains("uq_project_owner_path"),
        "{duplicate}"
    );

    sqlx::query("DELETE FROM project WHERE id = ?")
        .bind(ORG_ID)
        .execute(&pool)
        .await
        .expect("delete the org row");
    assert_eq!(
        count(&pool, "project_grant").await,
        0,
        "the foreign key still cascades"
    );
}

/// A grant whose `project_id` matches its project only by case or by a
/// trailing space satisfied the foreign key under the default collation and
/// is an orphan under `utf8mb4_nopad_bin`. Migration 10 fails loudly on it,
/// the ledger stays at 9, and once the row is corrected a re-run applies.
#[tokio::test]
async fn a_grant_matching_its_project_only_by_case_or_space_fails_the_migration() {
    for (name, variant) in [
        ("project_db_m10_gate_case", ORG_ID.to_uppercase()),
        ("project_db_m10_gate_space", format!("{ORG_ID} ")),
    ] {
        let pool = World::history_only(name, through_9()).await;
        seed_at_9(&pool, &variant).await;

        let err = full_set_over(&pool)
            .await
            .expect_err("an orphan grant refuses the foreign key's re-add");
        assert!(
            format!("{err:?}").contains("fk_project_grant_project"),
            "{variant:?}: {err:?}"
        );
        assert_eq!(
            ledger_head(&pool).await,
            9,
            "{variant:?}: 10 is not recorded"
        );

        sqlx::query("UPDATE project_grant SET project_id = ?")
            .bind(ORG_ID)
            .execute(&pool)
            .await
            .expect("correct the grant");
        assert_eq!(
            full_set_over(&pool).await.expect("the re-run applies"),
            10,
            "{variant:?}"
        );
        assert_eq!(count(&pool, "project_grant").await, 1, "{variant:?}");
    }
}

/// DDL is not transactional: a boot can finish migration 10's statements and
/// stop before the ledger records 10. The next boot runs it again over the
/// moved columns and the re-added key, and succeeds.
#[tokio::test]
async fn migration_10_is_safe_to_re_run() {
    let w = World::fresh("project_db_m10_rerun").await;
    sqlx::query("DELETE FROM yadgar_schema_migrations WHERE version = 10")
        .execute(&w.pool)
        .await
        .expect("forget 10");
    assert_eq!(full_set_over(&w.pool).await.expect("re-run"), 10);
}
