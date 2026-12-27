//! Migration 9, in its own file because `schema.rs` sits at the complexity
//! ceiling (500 lines). It is appended to the same list, and the
//! append-never-edit rule of `schema.rs` binds it the same way.

use yadgar_store::migrate::Migration;

/// The claim sweep's index (stage B2, ADR-1841; plan "The index").
///
/// The sweep deletes `project_write` rows older than `retention.claimDays` in
/// batches of 1,000, ordered by `created_at`. The primary key
/// `(project_id, user_id, idem_key)` is not ordered by time, so without this
/// index every batch scans the table and locks every old row it reads.
///
/// **MIGRATION 9, NOT THE PLAN'S 8.** The plan names 8; PX2's owned names
/// (ADR-1781, `owned_names.rs`) shipped as 8 first (#1223).
///
/// **`CREATE INDEX`, NOT THE PLAN'S `ALTER TABLE … ADD INDEX, ALGORITHM=INPLACE,
/// LOCK=NONE`.** The argocd migration gate (E4, ADR-1099) admits `ALTER TABLE`
/// only for `ADD COLUMN`, and admits no `ALGORITHM` or `LOCK` index option. A
/// plain `CREATE INDEX` is class B. MariaDB 11.8 builds a secondary InnoDB
/// index in place and without a write lock by default; what the plan's clauses
/// added was a refusal instead of a copying fallback, which this form gives up.
///
/// **`IF NOT EXISTS`, BECAUSE DDL IS NOT TRANSACTIONAL**, as migration 8: if
/// the index is built and the ledger row is not written, the next boot applies
/// this again instead of failing on a duplicate index name.
pub(super) fn migration() -> Migration {
    Migration {
        version: 9,
        name: "project_write_created_index".into(),
        sql: "CREATE INDEX IF NOT EXISTS ix_project_write_created ON project_write (created_at)"
            .into(),
    }
}
