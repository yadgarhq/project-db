//! `ArchiveProject` and `UnarchiveProject` — an owner retiring and restoring
//! an owned row (ADR-1785, OQ7).
//!
//! A STATUS FLIP AND NOTHING ELSE: `status` and `version` move, the name and
//! the aliases stay. An archived project answers reads and refuses writes
//! (ADR-0941), which is the gateway's to enforce. Org rows are archived only by
//! the seeder, through `SyncProjects` (ADR-0934).

use prost::Message as _;
use sqlx::{MySql, Transaction};
use tonic::Status;
use yadgar_dial::Deadline;

use crate::idem::{self, Claimed};
use crate::path;
use crate::pb::yadgar::common::v1::{Idempotency, Meta, Scope};
use crate::pb::yadgar::project::v1::*;
use crate::pooled::Pooled;
use crate::service::ProjectDb;
use crate::sql::internal;
use crate::write::owned;

/// THE ONE MESSAGE an org row gets from `ArchiveProject` and
/// `UnarchiveProject` alike (`FAILED_PRECONDITION`). Fixed text, so the
/// gateway's criterion can quote it whole.
const SEEDER_ONLY: &str = "an organisation project is archived and unarchived only by the \
     seeder (ADR-0934): it archives one when the GitOps declaration stops naming it, through \
     SyncProjects (ADR-0705, ADR-0936). Change that repository's seeder.registry instead";

/// One of the two verbs, as the shared body needs it.
struct Flip<'a> {
    rpc: &'static str,
    to: ProjectStatus,
    idempotency: Option<&'a Idempotency>,
    scope: &'a Option<Scope>,
    path: &'a str,
    expect_version: u64,
    payload: Vec<u8>,
}

impl ProjectDb {
    /// `caller` is the common name on the client certificate, as for
    /// [`ProjectDb::register_as`].
    pub async fn archive_as(
        &self,
        caller: Option<&str>,
        req: ArchiveProjectRequest,
        deadline: Deadline,
    ) -> Result<ArchiveProjectResponse, Status> {
        // ADR-1616: a 1213 runs the whole transaction again, up to 3 retries, 4 attempts in all.
        crate::sql::retrying(|| self.archive_once(caller, req.clone(), deadline)).await
    }

    async fn archive_once(
        &self,
        caller: Option<&str>,
        req: ArchiveProjectRequest,
        deadline: Deadline,
    ) -> Result<ArchiveProjectResponse, Status> {
        let mut canonical = req.clone();
        canonical.scope = None;
        canonical.idempotency = None;
        let flip = Flip {
            rpc: "ArchiveProject",
            to: ProjectStatus::Archived,
            idempotency: req.idempotency.as_ref(),
            scope: &req.scope,
            path: &req.path,
            expect_version: req.expect_version,
            payload: canonical.encode_to_vec(),
        };
        let meta = self
            .flip(caller, flip, deadline, |meta| ArchiveProjectResponse {
                meta,
            })
            .await?;
        Ok(meta)
    }

    /// The inverse of [`ProjectDb::archive_as`], with the same rules.
    pub async fn unarchive_as(
        &self,
        caller: Option<&str>,
        req: UnarchiveProjectRequest,
        deadline: Deadline,
    ) -> Result<UnarchiveProjectResponse, Status> {
        // ADR-1616: a 1213 runs the whole transaction again, up to 3 retries, 4 attempts in all.
        crate::sql::retrying(|| self.unarchive_once(caller, req.clone(), deadline)).await
    }

    async fn unarchive_once(
        &self,
        caller: Option<&str>,
        req: UnarchiveProjectRequest,
        deadline: Deadline,
    ) -> Result<UnarchiveProjectResponse, Status> {
        let mut canonical = req.clone();
        canonical.scope = None;
        canonical.idempotency = None;
        let flip = Flip {
            rpc: "UnarchiveProject",
            to: ProjectStatus::Active,
            idempotency: req.idempotency.as_ref(),
            scope: &req.scope,
            path: &req.path,
            expect_version: req.expect_version,
            payload: canonical.encode_to_vec(),
        };
        self.flip(caller, flip, deadline, |meta| UnarchiveProjectResponse {
            meta,
        })
        .await
    }

    /// Admit, claim (D9), find the row in the caller's set, flip, record.
    async fn flip<T, F>(
        &self,
        caller: Option<&str>,
        flip: Flip<'_>,
        deadline: Deadline,
        wrap: F,
    ) -> Result<T, Status>
    where
        T: prost::Message + Default,
        F: FnOnce(Option<Meta>) -> T,
    {
        owned::admit(flip.rpc, caller)?;
        let scope = owned::owner(flip.scope)?;
        path::validate("path", flip.path)?;

        let mut conn = Pooled::acquire(&self.pool, deadline).await?;
        let mut tx = conn.begin_read_committed().await?;
        self.injected(&mut tx).await?;
        let payload = flip.payload.clone();
        if let Claimed::Replay(original) =
            idem::claim(&mut tx, scope, flip.rpc, flip.idempotency, || payload).await?
        {
            tx.rollback().await.map_err(internal)?;
            return Ok(original);
        }
        match flipped(&mut tx, &flip, &scope.user_id).await {
            Ok(meta) => {
                let response = wrap(Some(meta));
                idem::record(&mut tx, scope, flip.idempotency, &response).await?;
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

/// The row after the flip. Already in the target status: the row unchanged,
/// BEFORE the version check, so a retry carrying the version it read before
/// its first delivery still succeeds (D9's spirit for a key-less retry).
async fn flipped(
    tx: &mut Transaction<'_, MySql>,
    flip: &Flip<'_>,
    user: &str,
) -> Result<Meta, Status> {
    let row = owned::target(tx, flip.path, user).await?;
    if !row.owned {
        return Err(Status::failed_precondition(SEEDER_ONLY));
    }
    if row.status == flip.to as i8 {
        return Ok(row.meta(row.version, &row.updated_by));
    }
    if row.version != flip.expect_version {
        return Err(owned::stale(
            flip.rpc,
            flip.path,
            flip.expect_version,
            row.version,
        ));
    }
    sqlx::query(
        "UPDATE project SET status = ?, version = version + 1, updated_at = CURRENT_TIMESTAMP,
                updated_by = ?
          WHERE id = ? AND version = ?",
    )
    .bind(flip.to as i8)
    .bind(user)
    .bind(&row.id)
    .bind(row.version)
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    Ok(row.meta(row.version + 1, user))
}
