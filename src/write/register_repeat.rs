//! A `RegisterProject` REPEAT: the caller registering a private path it
//! already owns (ADR-1767, ADR-1769).
//!
//! **A REPEAT IS ANSWERED WITH THE STORED ROW, NOT REFUSED.** The owner's
//! second registration of its own path is not a second claim on it, so the
//! answer is that row's `Meta`, under no key, the same key or a new one, and
//! whatever `display_name` the request carried. Nothing is written to the row:
//! the stored `display_name` and the stored spelling of the path win.
//!
//! What is NOT a repeat keeps its old answer, and that is decided above this
//! module: an org path and a foreign account segment are refused by `Class::of`
//! before any read (ADR-0954's no-oracle rule), and a former path in
//! `project_alias` is not a row in `project`, so [`own_row`] does not find it
//! and `register` answers `ALREADY_EXISTS`.

use sqlx::{MySql, Row, Transaction};
use tonic::Status;

use crate::idem;
use crate::pb::yadgar::common::v1::{Idempotency, Meta, Scope};
use crate::pb::yadgar::project::v1::RegisterProjectResponse;
use crate::sql::internal;

/// The caller's OWN row at `path`, as the `Meta` a registration answers with.
///
/// **NO ALIAS ARM**, which is why `read::get` is not reused: a former path
/// belongs to whichever project holds it, and is never a repeat.
///
/// `path = ?` compares under the column's collation (`utf8mb4_general_ci`,
/// migration 4), the same one `uq_project_path` enforces — so a repeat in
/// another ASCII-case spelling finds the one row the index allows, and the
/// answer carries the STORED spelling.
///
/// **A PLAIN READ, AND RIGHT ONLY AT READ COMMITTED.** `register` calls it a
/// second time after losing an INSERT race, when the row it must find was
/// committed after this transaction's first read. At REPEATABLE READ that read
/// does not fail: measured on MariaDB 11.8, it silently answers from the
/// transaction's old snapshot, finds no row, and `register` answers a wrong
/// `ALREADY_EXISTS` (ADR-1758, `Pooled::begin_read_committed`).
///
/// The timestamps are absent for the reason `meta_of` gives, so a repeat and
/// the first registration answer with the same `Meta`.
pub(super) async fn own_row(
    tx: &mut Transaction<'_, MySql>,
    path: &str,
    owner: &str,
) -> Result<Option<Meta>, Status> {
    let row = sqlx::query(
        "SELECT id, version, path, owner_user_id, created_by, updated_by
           FROM project WHERE path = ? AND owner_user_id = ?",
    )
    .bind(path)
    .bind(owner)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let Some(row) = row else {
        return Ok(None);
    };
    // EXHAUSTIVE, NEVER `..Default::default()` — the argument `meta_of` makes.
    Ok(Some(Meta {
        id: row.try_get("id").map_err(internal)?,
        version: row.try_get("version").map_err(internal)?,
        project_id: row.try_get("path").map_err(internal)?,
        owner_user_id: row.try_get("owner_user_id").map_err(internal)?,
        team_id: String::new(),
        visibility: 0,
        created_by: row.try_get("created_by").map_err(internal)?,
        updated_by: row.try_get("updated_by").map_err(internal)?,
        created_at: None,
        updated_at: None,
        deleted_at: None,
        derived_from: Vec::new(),
    }))
}

/// Answer with `meta`: record it under the caller's key, if any, and commit.
///
/// The fresh registration and the repeat end the same way, so a retry of
/// either replays what the first delivery answered (D9).
pub(super) async fn answer(
    mut tx: Transaction<'_, MySql>,
    scope: &Scope,
    idem_key: Option<&Idempotency>,
    meta: Meta,
) -> Result<RegisterProjectResponse, Status> {
    let response = RegisterProjectResponse { meta: Some(meta) };
    idem::record(&mut tx, scope, idem_key, &response).await?;
    tx.commit().await.map_err(internal)?;
    Ok(response)
}
