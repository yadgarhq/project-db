//! `RenameProject` — an owner's rename of an owned row (ADR-1784, R6 (4)).
//!
//! A rename is a LABEL change. Every store keeps the project's id (ADR-1781),
//! so no record moves; the old name stays as an alias of the same owner, so a
//! claim spelled the old way still lands on the row (D53).

use prost::Message as _;
use sqlx::{MySql, Transaction};
use tonic::Status;
use yadgar_dial::Deadline;

use crate::idem::{self, Claimed};
use crate::path;
use crate::pb::yadgar::project::v1::*;
use crate::pooled::Pooled;
use crate::service::ProjectDb;
use crate::sql::internal;
use crate::write::owned::{self, Target};

impl ProjectDb {
    /// `caller` is the common name on the client certificate, as for
    /// [`ProjectDb::register_as`].
    pub async fn rename_as(
        &self,
        caller: Option<&str>,
        req: RenameProjectRequest,
        deadline: Deadline,
    ) -> Result<RenameProjectResponse, Status> {
        // ADR-1616: a 1213 runs the whole transaction again, up to 3 retries, 4 attempts in all.
        crate::sql::retrying(|| self.rename_once(caller, req.clone(), deadline)).await
    }

    async fn rename_once(
        &self,
        caller: Option<&str>,
        req: RenameProjectRequest,
        deadline: Deadline,
    ) -> Result<RenameProjectResponse, Status> {
        owned::admit("RenameProject", caller)?;
        let scope = owned::owner(&req.scope)?;
        path::validate("from_path", &req.from_path)?;
        path::validate("to_path", &req.to_path)?;
        path::refuse_reserved_root("to_path", &req.to_path)?;

        let mut conn = Pooled::acquire(&self.pool, deadline).await?;
        let mut tx = conn.begin_read_committed().await?;
        self.injected(&mut tx).await?;
        let payload = || {
            let mut canonical = req.clone();
            canonical.scope = None;
            canonical.idempotency = None;
            canonical.encode_to_vec()
        };
        if let Claimed::Replay(original) = idem::claim(
            &mut tx,
            scope,
            "RenameProject",
            req.idempotency.as_ref(),
            payload,
        )
        .await?
        {
            tx.rollback().await.map_err(internal)?;
            return Ok(original);
        }
        owned::hold_off_syncs(&mut tx).await?;
        match moved(&mut tx, &req, &scope.user_id).await {
            Ok(response) => {
                idem::record(&mut tx, scope, req.idempotency.as_ref(), &response).await?;
                tx.commit().await.map_err(internal)?;
                Ok(response)
            }
            Err(refusal) => {
                tx.rollback().await.map_err(internal)?;
                Err(refusal)
            }
        }
    }
}

/// Every check, then the two writes. Any refusal leaves the transaction for
/// the caller to roll back.
async fn moved(
    tx: &mut Transaction<'_, MySql>,
    req: &RenameProjectRequest,
    user: &str,
) -> Result<RenameProjectResponse, Status> {
    let row = owned::target(tx, &req.from_path, user).await?;
    if !row.owned {
        return Err(Status::failed_precondition(format!(
            "RenameProject: {:?} is an organisation project. Its name is declared in the GitOps \
             repository and written only by the seeder through SyncProjects (ADR-0934, \
             ADR-0936)",
            req.from_path
        )));
    }
    if row.status != ProjectStatus::Active as i8 {
        return Err(Status::failed_precondition(format!(
            "RenameProject: {:?} is archived; unarchive it first (ADR-1785)",
            req.from_path
        )));
    }
    if row.version != req.expect_version {
        return Err(owned::stale(
            "RenameProject",
            &req.from_path,
            req.expect_version,
            row.version,
        ));
    }
    // THE CLASS IS KEPT: `local/` to `local/`, a repo name to a repo name.
    let kind = path::kind_of(true, &row.path) as i32;
    path::owned_kind("to_path", kind, &req.to_path)?;
    let case_only = row.path.eq_ignore_ascii_case(&req.to_path);
    if !case_only {
        owned::refuse_taken(tx, &req.to_path, user, Some(&row.id)).await?;
    }
    relabel(tx, &row, &req.to_path, user, case_only).await?;
    Ok(RenameProjectResponse {
        meta: Some(row.meta(row.version + 1, user)),
    })
}

/// The writes: the old name becomes an alias of the same owner (unless the
/// rename changes only ASCII case, when the old name IS the new one under the
/// collation), an alias the row already held at the new name is reclaimed,
/// and the row moves under D8's compare-and-set.
///
/// The alias INSERT is insert-first: a primary key collision is the signal,
/// never a read that a concurrent writer could invalidate (ADR-0513).
async fn relabel(
    tx: &mut Transaction<'_, MySql>,
    row: &Target,
    to: &str,
    user: &str,
    case_only: bool,
) -> Result<(), Status> {
    if !case_only {
        sqlx::query(
            "DELETE FROM project_alias WHERE owner_key = ? AND alias_path = ? AND project_id = ?",
        )
        .bind(user)
        .bind(to)
        .bind(&row.id)
        .execute(&mut **tx)
        .await
        .map_err(internal)?;
        let inserted = sqlx::query(
            "INSERT INTO project_alias (owner_key, alias_path, project_id) VALUES (?, ?, ?)",
        )
        .bind(user)
        .bind(&row.path)
        .bind(&row.id)
        .execute(&mut **tx)
        .await;
        taken(inserted, &row.path)?;
    }
    let updated = sqlx::query(
        "UPDATE project SET path = ?, version = version + 1, updated_at = CURRENT_TIMESTAMP,
                updated_by = ?
          WHERE id = ? AND version = ?",
    )
    .bind(to)
    .bind(user)
    .bind(&row.id)
    .bind(row.version)
    .execute(&mut **tx)
    .await;
    taken(updated, to)
}

/// A unique violation is the name being taken; anything else is the engine's.
fn taken(
    result: Result<sqlx::mysql::MySqlQueryResult, sqlx::Error>,
    name: &str,
) -> Result<(), Status> {
    match result {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => Err(Status::already_exists(
            format!("you already have a project named {name:?}"),
        )),
        Err(e) => Err(internal(e)),
    }
}
