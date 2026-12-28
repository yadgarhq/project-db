//! `RegisterProject` — an owned (PRIVATE or LOCAL) row for `scope.user_id`
//! (ADR-1781, ADR-1784). Its caller is `project`'s `CreateProject`, which a
//! human reaches through `yaadgaar project create`.

use prost::Message as _;
use sqlx::{MySql, Transaction};
use tonic::Status;
use yadgar_dial::Deadline;

use crate::idem::{self, Claimed};
use crate::path;
use crate::pb::yadgar::common::v1::{Meta, Visibility};
use crate::pb::yadgar::project::v1::*;
use crate::pooled::Pooled;
use crate::service::ProjectDb;
use crate::sql::internal;
use crate::write::owned;
use crate::write::register_repeat::{answer, own_row};

/// The width of `project.display_name`, IN CHARACTERS, because that is what
/// stores it.
///
/// **CHARACTERS AND NOT BYTES.** The column is `display_name VARCHAR(255)` on
/// `CHARSET=utf8mb4` (`crate::schema`, migration 1), and `VARCHAR(n)` in utf8mb4
/// bounds CHARACTERS. This bound was checked with `String::len`, which counts
/// BYTES, so the two disagreed by up to four to one. Measured on
/// `mariadb:11.8.9` — the image this repository's README stands up — against the
/// column exactly as the migration declares it, at the stock `sql_mode`
/// (`STRICT_TRANS_TABLES,…`):
///
/// | display_name    | characters | bytes | outcome                                          |
/// | --------------- | ---------- | ----- | ------------------------------------------------ |
/// | 255 × `l`       | 255        | 255   | stored                                           |
/// | 256 × `l`       | 256        | 256   | `ERROR 1406 Data too long for column 'display_name'` |
/// | 255 × `U+1F600` | 255        | 1020  | stored                                           |
/// | 256 × `U+1F600` | 256        | 1024  | `ERROR 1406 Data too long for column 'display_name'` |
/// | 64 × `U+1F600`  | 64         | 256   | stored                                           |
///
/// So the byte check was wrong in ONE direction, and that is worth stating
/// rather than leaving a reader to assume the symmetric case. A value passing a
/// 255-BYTE test can never exceed 255 characters, so nothing the column refuses
/// ever reached it — unlike `iam`'s `MAX_LABEL_BYTES`, which was also off by one
/// and did admit a value the column refused. What it did was REFUSE: the last
/// row of the table is a sixty-four-character name the column stores without
/// complaint, turned away as "255 characters" by a message counting something
/// else. A caller naming a project in Persian, Japanese or emoji met a limit a
/// quarter of the one the schema declares.
///
/// **THE NUMBER IS THE COLUMN'S, AND THAT COUPLING IS DELIBERATE**, the same
/// argument `iam`'s `MAX_LABEL_CHARS` makes: a `VARCHAR` width does not drift on
/// its own, it is a declaration in a migration somebody edits. Refusing here
/// makes the outcome this service's own and independent of a `sql_mode` it
/// neither sets nor checks — under `sql_mode = ''` the same INSERT stores a
/// CLIPPED 255-character name and reports success. If the column widens, this
/// constant is what has to move with it.
///
/// **`path::MAX_LEN` IS LEFT COUNTING BYTES AND THAT IS NOT THE SAME DEFECT.**
/// It guards the same utf8mb4 width, but `path::validate` admits only
/// `[A-Za-z0-9._-]`, where a character is one byte — and its length check runs
/// BEFORE the value is echoed into a refusal, which is a bound on how long a log
/// line a caller can ask for. That one is a byte question and stays a byte
/// check.
const MAX_DISPLAY_NAME_CHARS: usize = 255;

impl ProjectDb {
    /// Registration is an ADMINISTRATIVE act — GitOps or CLI, like configuration
    /// (D43). Agents resolve and read; they never mint a partition key (D52).
    ///
    /// `caller` is the common name on the client certificate the listener
    /// verified, which the gRPC handler reads with
    /// [`yadgar_lifecycle::serve_tls::caller_common_name`]. It is a parameter for
    /// the reason [`ProjectDb::sync_as`] gives: over the wire there is no way to
    /// supply it except by presenting the certificate.
    pub async fn register_as(
        &self,
        caller: Option<&str>,
        req: RegisterProjectRequest,
        deadline: Deadline,
    ) -> Result<RegisterProjectResponse, Status> {
        // ADR-1616: a 1213 runs the whole transaction again, up to 3 retries, 4 attempts in all.
        crate::sql::retrying(|| self.register_once(caller, req.clone(), deadline)).await
    }

    async fn register_once(
        &self,
        caller: Option<&str>,
        req: RegisterProjectRequest,
        deadline: Deadline,
    ) -> Result<RegisterProjectResponse, Status> {
        // THE CALLER CHECK COMES BEFORE THE STORE (ADR-1007): before the path
        // is validated and before the pool is touched.
        owned::admit("RegisterProject", caller)?;
        self.register(req, deadline).await
    }

    /// The registration itself, for an admitted caller only.
    async fn register(
        &self,
        req: RegisterProjectRequest,
        deadline: Deadline,
    ) -> Result<RegisterProjectResponse, Status> {
        let scope = owned::owner(&req.scope)?;
        path::validate("path", &req.path)?;
        // Above the transaction on a COST argument: a request that cannot
        // succeed should not take a connection out of the pool to be told so.
        // A refusal below the claim would roll it back anyway (`src/idem.rs`).
        path::refuse_reserved_root("path", &req.path)?;
        let kind = path::owned_kind("path", req.kind, &req.path)?;
        // EMPTY IS LEGITIMATE: a display name is presentation. COUNTED IN
        // CHARACTERS, because the column is — see [`MAX_DISPLAY_NAME_CHARS`].
        let display_name_chars = req.display_name.chars().count();
        if display_name_chars > MAX_DISPLAY_NAME_CHARS {
            return Err(Status::invalid_argument(format!(
                "display_name is {display_name_chars} characters and the limit is \
                 {MAX_DISPLAY_NAME_CHARS}"
            )));
        }
        // `ck_project_class` admits exactly one of `source_repo` and an owner,
        // so an owned row with a repository cannot exist; say so here rather
        // than as the engine's opaque `INTERNAL`.
        if !req.source_repo.is_empty() {
            return Err(Status::invalid_argument(format!(
                "source_repo was sent as {:?} for the owned project {:?}. An owned project \
                 carries an owner, never a repository; an organisation project's repository \
                 arrives through SyncProjects. Omit source_repo",
                req.source_repo, req.path
            )));
        }

        let mut conn = Pooled::acquire(&self.pool, deadline).await?;
        // READ COMMITTED, because a lost INSERT race below reads a row committed
        // after this transaction's first read (ADR-1758; see
        // `Pooled::begin_read_committed`). The claim stays the first statement.
        let mut tx = conn.begin_read_committed().await?;
        self.injected(&mut tx).await?;
        if let Claimed::Replay(original) = idem::claim(
            &mut tx,
            scope,
            "RegisterProject",
            req.idempotency.as_ref(),
            || req.payload(),
        )
        .await?
        {
            tx.rollback().await.map_err(internal)?;
            return Ok(original);
        }

        owned::hold_off_syncs(&mut tx).await?;

        // THE CALLER'S OWN ROW IS A REPEAT, answered with that row, archived or
        // not, and nothing is written to it (ADR-1769's repeat rule, kept by
        // ADR-1784). Before R2: a row that exists discloses nothing new.
        if let Some((meta, status)) = own_row(&mut tx, &req.path, &scope.user_id).await? {
            return answer(tx, scope, req.idempotency.as_ref(), meta, true, status).await;
        }

        // R2, then the caller's own former names.
        if let Err(refusal) = owned::refuse_taken(&mut tx, &req.path, &scope.user_id, None).await {
            tx.rollback().await.map_err(internal)?;
            return Err(refusal);
        }

        // UUIDv7: time-ordered, so keyset pagination and index locality behave
        // (D42). The URN is what leaves this service; the raw uuid never does.
        let id = format!("yadgar:project:{}", uuid::Uuid::now_v7());
        if let Err(e) = insert(&mut tx, &id, &req, kind, &scope.user_id).await {
            // `uq_project_owner_path` is the only unique index on this table
            // besides the id, so a duplicate here is the caller's own name. It
            // is the ENGINE rather than a check that decides it, which is what
            // makes the answer right under two concurrent registrations.
            if matches!(&e, sqlx::Error::Database(db) if db.is_unique_violation()) {
                // A LOST RACE WITH THE OWNER'S OWN CONCURRENT REGISTRATION is a
                // repeat too, so look again before refusing — in this same
                // transaction, which READ COMMITTED lets see the winner's row.
                if let Some((meta, status)) = own_row(&mut tx, &req.path, &scope.user_id).await? {
                    return answer(tx, scope, req.idempotency.as_ref(), meta, true, status).await;
                }
                tx.rollback().await.map_err(internal)?;
                return Err(Status::already_exists(format!(
                    "a project is already registered at {:?}",
                    req.path
                )));
            }
            tx.rollback().await.map_err(internal)?;
            return Err(internal(e));
        }

        let meta = meta_of(&id, &scope.user_id);
        let active = ProjectStatus::Active;
        answer(tx, scope, req.idempotency.as_ref(), meta, false, active).await
    }
}

/// The one `INSERT` a registration makes: version 1, ACTIVE, owned by `actor`,
/// PRIVATE-visible (D12's default for an owned row), and `actor` as both audit
/// columns. `kind` is not stored: it is computed on read (ADR-0569).
async fn insert(
    tx: &mut Transaction<'_, MySql>,
    id: &str,
    req: &RegisterProjectRequest,
    _kind: ProjectKind,
    actor: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO project
           (id, version, path, display_name, status, source_repo, owner_user_id, visibility,
            created_by, updated_by)
         VALUES (?, 1, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&req.path)
    .bind(&req.display_name)
    // ACTIVE, assigned. `RegisterProjectRequest` carries no status field, so
    // there is nothing here a caller could have asked for and been refused.
    .bind(ProjectStatus::Active as i8)
    .bind(None::<&str>) // `source_repo`: an owned row carries an owner instead.
    .bind(actor)
    .bind(Visibility::Private as i8)
    .bind(actor)
    .bind(actor)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// The `Meta` a mutating rpc answers with.
///
/// **EXHAUSTIVE, NEVER `..Default::default()`.** A rest pattern on a generated
/// struct compiles for ever and silently leaves whatever the contract adds next
/// at its zero value. Spelling the fields out makes a contract bump a compile
/// error somebody has to answer.
///
/// **THE TIMESTAMPS ARE ABSENT HERE, AND THAT IS A STATEMENT RATHER THAN AN
/// OMISSION.** They are the engine's `CURRENT_TIMESTAMP`, so reporting them would
/// mean reading the row back for a value no caller of a write has asked for.
/// `GetProject` returns them.
///
/// **`owner_user_id` IS `actor`, THE SAME VALUE THE `INSERT` STORED**, and
/// `project_id` is the row's own id: a project lives in itself, and a
/// `Meta.project_id` is never a name (ADR-1781). `team_id` and `visibility`
/// stay empty for the reason `rows.rs` gives.
fn meta_of(id: &str, actor: &str) -> Meta {
    Meta {
        id: id.to_string(),
        version: 1,
        project_id: id.to_string(),
        owner_user_id: actor.to_string(),
        team_id: String::new(),
        visibility: 0,
        created_by: actor.to_string(),
        updated_by: actor.to_string(),
        created_at: None,
        updated_at: None,
        deleted_at: None,
        derived_from: Vec::new(),
    }
}

/// The bytes D9's fingerprint is taken over.
///
/// Stated as "clear the two, keep the rest" rather than as a list of the fields
/// to hash. The list would be the same today and would silently stop being right
/// the day the contract grows a field: a new one nobody added here would be
/// omitted from the digest, and a request differing only in it would be replayed.
/// The exclusions are what this module has actually decided about — see the
/// header of `src/idem.rs`.
///
/// `RenameProject`, `ArchiveProject` and `UnarchiveProject` clear the same two
/// fields inline (`src/write/rename.rs`, `src/write/archive.rs`).
trait Payload {
    fn payload(&self) -> Vec<u8>;
}

impl Payload for RegisterProjectRequest {
    fn payload(&self) -> Vec<u8> {
        let mut canonical = self.clone();
        canonical.scope = None;
        canonical.idempotency = None;
        canonical.encode_to_vec()
    }
}
