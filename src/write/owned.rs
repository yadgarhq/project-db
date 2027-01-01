//! What the owned-row verbs share (ADR-1781, ADR-1784, ADR-1785):
//! `RegisterProject`, `RenameProject`, `ArchiveProject` and `UnarchiveProject`.
//!
//! - The caller gate: `project`'s leaf only (ADR-1007).
//! - The owner: `scope.user_id`, a canonical `yadgar:user:<uuidv7>`.
//! - The sentinel lock, taken SHARED, so R2 cannot race a sync.
//! - R2: a seeded namespace is reserved whole.
//! - The caller's set: every org row plus the caller's own rows.

use sqlx::{MySql, Row, Transaction};
use tonic::Status;

use crate::path;
use crate::pb::yadgar::common::v1::{Meta, Scope};
use crate::pb::yadgar::project::v1::ProjectStatus;
use crate::service::REGISTER_CALLER;
use crate::sql::{internal, scope_of};
use yadgar_telemetry::grpc::store_refusal::refuse;
use yadgar_telemetry::pb::yadgar::common::v1::StoreRefusalReason;

/// Admit `project`'s leaf and refuse every other caller, or no caller at all
/// (ADR-1007, the gate `SyncProjects` has had since ADR-0936).
///
/// **VERIFICATION ALONE ADMITS NOBODY HERE.** Every module's client leaf
/// verifies against the same internal authority, so a `required` listener lets
/// `gateway`, `task`, `iam` and the seeder through the handshake. Without this
/// check, any of them could write an owned row in any account's name its own
/// `Scope` claimed.
pub(super) fn admit(rpc: &str, caller: Option<&str>) -> Result<(), Status> {
    if caller == Some(REGISTER_CALLER) {
        return Ok(());
    }
    Err(Status::permission_denied(format!(
        "{rpc} is callable by `project` only (ADR-1007): the client certificate must name \
         {REGISTER_CALLER:?}, and this one names {}. Every module's leaf verifies against the \
         same authority, so verification alone admits nobody here",
        caller.map_or_else(|| "no caller".to_string(), |c| format!("{c:?}"))
    )))
}

/// The Scope and its owner. The owner must be a canonical user id: an empty or
/// malformed one would still be non-NULL, so `ck_project_class` would accept
/// the row, but `owner_key` would put an empty owner in the org partition.
/// `user_id` is the gateway's attestation and unbounded, so it is named and
/// never echoed.
pub(super) fn owner(scope: &Option<Scope>) -> Result<&Scope, Status> {
    let scope = scope_of(scope)?;
    if path::account_segment(&scope.user_id).is_none() {
        return Err(Status::invalid_argument(
            "scope.user_id is not a canonical `yadgar:user:<lowercase uuidv7>` id, so it can \
             own no project (ADR-1781)",
        ));
    }
    Ok(scope)
}

/// THE SENTINEL ROW, SHARED. `SyncProjects` takes it `FOR UPDATE` before it
/// reads anything (migration 5), so an owned write that holds it shared sees
/// every root a committed sync added, and no sync can add one between this
/// write's R2 check and its commit. Two owned writes do not block each other.
/// It is a record lock on a row that always exists, so ADR-0513's objection to
/// gap locks does not apply.
pub(super) async fn hold_off_syncs(tx: &mut Transaction<'_, MySql>) -> Result<(), Status> {
    sqlx::query("SELECT id FROM project_sync_lock WHERE id = 1 LOCK IN SHARE MODE")
        .fetch_one(&mut **tx)
        .await
        .map_err(internal)
        .map(|_| ())
}

/// R2 (ADR-1781): a namespace the seeder registers as a root is reserved
/// whole, and no owned name equals an org name or an org alias. The answer
/// names the repository whose `seeder.registry` adds a project there.
///
/// A seeded root is an ACTIVE single-segment org row; an archived root
/// reserves nothing. An exact org name or org alias is refused whatever its
/// status, because the walk would then match two rows for one name.
async fn refuse_reserved(tx: &mut Transaction<'_, MySql>, name: &str) -> Result<(), Status> {
    // A `local/` name is never under a seeded root: a sync refuses to declare
    // `local`, and the walk ignores a squatted row there (`read::resolve`).
    if path::is_private_class(name) {
        return Ok(());
    }
    let root = path::first_segment(name);
    let anchor: Option<(Option<String>, i8)> = sqlx::query_as(
        "SELECT source_repo, status FROM project WHERE owner_user_id IS NULL AND path = ?",
    )
    .bind(root)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let repo = anchor
        .as_ref()
        .and_then(|(repo, _)| repo.clone())
        .unwrap_or_default();
    if anchor
        .as_ref()
        .is_some_and(|(_, status)| *status == ProjectStatus::Active as i8)
    {
        return Err(reserved(&format!(
            "{root:?} is an organisation namespace declared in {repo}"
        )));
    }
    let exact: Option<Option<String>> = sqlx::query_scalar(
        "SELECT p.source_repo FROM project p
          WHERE p.owner_user_id IS NULL AND p.path = ?
         UNION ALL
         SELECT p.source_repo FROM project_alias a JOIN project p ON p.id = a.project_id
          WHERE a.owner_key = '' AND a.alias_path = ?
         LIMIT 1",
    )
    .bind(name)
    .bind(name)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    if let Some(own_repo) = exact {
        let repo = if repo.is_empty() {
            own_repo.unwrap_or_default()
        } else {
            repo
        };
        return Err(reserved(&format!(
            "{name:?} is an organisation project name declared in {repo}"
        )));
    }
    Ok(())
}

fn reserved(what: &str) -> Status {
    Status::failed_precondition(format!(
        "PROJECT_NAMESPACE_RESERVED: {what}. Add the project to that repository's \
         seeder.registry (ADR-1781)"
    ))
}

/// R2 for `name`, then `owner`'s own former names: a name that is an alias of
/// one of `owner`'s rows other than `this` is taken (`ALREADY_EXISTS`), since
/// one name would then mean two things (D53).
pub(super) async fn refuse_taken(
    tx: &mut Transaction<'_, MySql>,
    name: &str,
    owner: &str,
    this: Option<&str>,
) -> Result<(), Status> {
    refuse_reserved(tx, name).await?;
    match own_alias(tx, name, owner).await? {
        Some(project) if Some(project.as_str()) != this => Err(Status::already_exists(format!(
            "{name:?} is a former name of your project {project} and still resolves to it \
             (D53). Using it again would make one name mean two things"
        ))),
        _ => Ok(()),
    }
}

/// Which of `owner`'s rows, if any, holds `alias` as a former name.
async fn own_alias(
    tx: &mut Transaction<'_, MySql>,
    alias: &str,
    owner: &str,
) -> Result<Option<String>, Status> {
    sqlx::query_scalar::<_, String>(
        "SELECT project_id FROM project_alias WHERE owner_key = ? AND alias_path = ?",
    )
    .bind(owner)
    .bind(alias)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)
}

/// A row in the caller's set, as an owned-row verb needs it.
pub(super) struct Target {
    pub(super) id: String,
    pub(super) path: String,
    pub(super) owned: bool,
    pub(super) status: i8,
    pub(super) version: u64,
    pub(super) owner: String,
    pub(super) created_by: String,
    pub(super) updated_by: String,
}

/// The row named `name` in `user`'s set (every org row and `user`'s own),
/// locked for the write. Another user's row is not in the set, so it answers
/// `NOT_FOUND` exactly as an absent one does and discloses nothing. Two rows
/// (an org row and an own row of one name) are unreachable through R2 and the
/// sync guards; if a store holds them anyway the verb refuses rather than
/// picking one.
pub(super) async fn target(
    tx: &mut Transaction<'_, MySql>,
    name: &str,
    user: &str,
) -> Result<Target, Status> {
    let rows = sqlx::query(
        "SELECT id, path, owner_user_id, status, version, created_by, updated_by FROM project
          WHERE path = ? AND owner_key IN ('', ?) FOR UPDATE",
    )
    .bind(name)
    .bind(user)
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    match rows.as_slice() {
        [] => Err(not_in_scope(format!(
            "no project named {name:?} is registered for you"
        ))),
        [row] => {
            let owner: Option<String> = row.try_get("owner_user_id").map_err(internal)?;
            Ok(Target {
                id: row.try_get("id").map_err(internal)?,
                path: row.try_get("path").map_err(internal)?,
                owned: owner.is_some(),
                status: row.try_get("status").map_err(internal)?,
                version: row.try_get("version").map_err(internal)?,
                owner: owner.unwrap_or_default(),
                created_by: row.try_get("created_by").map_err(internal)?,
                updated_by: row.try_get("updated_by").map_err(internal)?,
            })
        }
        _ => Err(ambiguous(name)),
    }
}

/// The refusal for a name that matches more than one row in a caller's set.
pub(crate) fn ambiguous(name: &str) -> Status {
    Status::failed_precondition(format!(
        "{name:?} matches more than one project (an organisation project and one of your own). \
         This store refuses rather than picks one; tell the operator"
    ))
}

/// NOT_FOUND for a row outside the caller's scope, with the internal store
/// reason NOT_FOUND_IN_SCOPE (yaadgaar 154). `project` reads the reason for its
/// log and counter only; the code and the words are the caller's answer.
pub(crate) fn not_in_scope(message: String) -> Status {
    refuse(
        tonic::Code::NotFound,
        StoreRefusalReason::NotFoundInScope,
        message,
    )
}

/// FAILED_PRECONDITION for a row the caller can see and may not change this
/// way (an organisation row, an archived row), with the internal store reason
/// NOT_MODIFIABLE (yaadgaar 154).
pub(super) fn not_modifiable(message: impl Into<String>) -> Status {
    refuse(
        tonic::Code::FailedPrecondition,
        StoreRefusalReason::NotModifiable,
        message,
    )
}

/// The refusal when `expect_version` does not match the row (D8), with the
/// internal store reason VERSION_MOVED (yaadgaar 154).
pub(super) fn stale(rpc: &str, name: &str, expected: u64, stored: u64) -> Status {
    let message = format!(
        "{rpc}: {name:?} is at version {stored}, not {expected}. Read it again and retry (D8)"
    );
    refuse(
        tonic::Code::FailedPrecondition,
        StoreRefusalReason::VersionMoved,
        message,
    )
}

impl Target {
    /// The `Meta` an owned-row verb answers with, after a write by `actor` that
    /// left the row at `version`. Exhaustive, never `..Default::default()`.
    pub(super) fn meta(&self, version: u64, updated_by: &str) -> Meta {
        Meta {
            id: self.id.clone(),
            version,
            project_id: self.id.clone(),
            owner_user_id: self.owner.clone(),
            team_id: String::new(),
            visibility: 0,
            created_by: self.created_by.clone(),
            updated_by: updated_by.to_string(),
            created_at: None,
            updated_at: None,
            deleted_at: None,
            derived_from: Vec::new(),
        }
    }
}
