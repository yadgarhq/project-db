//! A `RegisterProject` REPEAT: the caller registering a name it already owns
//! (ADR-1769's repeat rule, kept by ADR-1784).
//!
//! **A REPEAT IS ANSWERED WITH THE STORED ROW, NOT REFUSED.** The owner's
//! second registration of its own path is not a second claim on it, so the
//! answer is that row's `Meta`, under no key, the same key or a new one, and
//! whatever `display_name` the request carried. Nothing is written to the row:
//! the stored `display_name` and the stored spelling of the path win.
//!
//! The answer says so: `existed = true`, with the row's stored status, so a
//! repeat of an archived row reports it archived and unarchives nothing.
//!
//! What is NOT a repeat keeps its own answer: another user's row of the same
//! name is not the caller's and does not block it (ADR-1781), and a former name
//! in `project_alias` is not a row in `project`, so [`own_row`] does not find
//! it and `register` answers `ALREADY_EXISTS`.

use sqlx::{MySql, Row, Transaction};
use tonic::Status;

use crate::idem;
use crate::pb::yadgar::common::v1::{Idempotency, Meta, Scope};
use crate::pb::yadgar::project::v1::{ProjectStatus, RegisterProjectResponse};
use crate::sql::internal;

/// The caller's OWN row at `path`, as the `Meta` a registration answers with.
///
/// **NO ALIAS ARM**, which is why `read::get` is not reused: a former path
/// belongs to whichever project holds it, and is never a repeat.
///
/// `path = ?` compares under the column's collation (`utf8mb4_general_ci`,
/// migration 4), the same one `uq_project_owner_path` enforces — so a repeat in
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
) -> Result<Option<(Meta, ProjectStatus)>, Status> {
    let row = sqlx::query(
        "SELECT id, version, status, owner_user_id, created_by, updated_by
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
    let id: String = row.try_get("id").map_err(internal)?;
    let status =
        ProjectStatus::try_from(i32::from(row.try_get::<i8, _>("status").map_err(internal)?))
            .unwrap_or(ProjectStatus::Unspecified);
    // EXHAUSTIVE, NEVER `..Default::default()` — the argument `meta_of` makes.
    // `project_id` is the row's own id, never its name (ADR-1781).
    let meta = Meta {
        id: id.clone(),
        version: row.try_get("version").map_err(internal)?,
        project_id: id,
        owner_user_id: row.try_get("owner_user_id").map_err(internal)?,
        team_id: String::new(),
        visibility: 0,
        created_by: row.try_get("created_by").map_err(internal)?,
        updated_by: row.try_get("updated_by").map_err(internal)?,
        created_at: None,
        updated_at: None,
        deleted_at: None,
        derived_from: Vec::new(),
    };
    Ok(Some((meta, status)))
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
    existed: bool,
    status: ProjectStatus,
) -> Result<RegisterProjectResponse, Status> {
    let response = RegisterProjectResponse {
        meta: Some(meta),
        existed,
        status: status as i32,
    };
    idem::record(&mut tx, scope, idem_key, &response).await?;
    tx.commit().await.map_err(internal)?;
    Ok(response)
}
