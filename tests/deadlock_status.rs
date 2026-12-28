//! What an RPC answers on lock contention (ADR-1616, stage B2).
//!
//! "Every -db service, on MariaDB error 1213 (deadlock), retries the whole
//! transaction up to 3 times inside its own deadline, then answers
//! UNAVAILABLE. On error 1205 (lock wait timeout) it answers UNAVAILABLE with
//! no retry." project-db used to answer `ABORTED` to both, with no retry.
//!
//! The errors are real engine errors, raised with `SIGNAL` inside the RPC's
//! transaction by the `test-support` hook, so the mapping is the production
//! one.

mod support;

use support::{World, CLAIM_PATH, U1};
use yadgar_project_db::service::ProjectDb;

async fn world(name: &str, errors: &[u16]) -> World {
    let w = World::fresh(name).await;
    World {
        db: ProjectDb::with_injected(w.pool.clone(), errors.iter().copied()),
        pool: w.pool,
    }
}

/// 1213 twice, then a clean attempt: the RPC answers OK, and exactly one
/// project exists — the two refused attempts rolled back whole.
#[tokio::test]
async fn two_deadlocks_then_a_commit_answers_ok() {
    let w = world("pdb_dl_two", &[1213, 1213]).await;
    w.register_as(CLAIM_PATH, "Retried", U1, Some("k-two"))
        .await
        .expect("OK after two deadlocks");
    assert_eq!(w.db.injected_left(), 0);
    assert_eq!(w.project_count().await, 1);
}

/// 1213 on all four attempts (1 try + 3 retries): `UNAVAILABLE`, and nothing
/// written. A fifth injected error stays unused: four attempts in all.
#[tokio::test]
async fn four_deadlocks_answer_unavailable() {
    let w = world("pdb_dl_four", &[1213, 1213, 1213, 1213, 1213]).await;
    let status = w
        .register_as(CLAIM_PATH, "Never", U1, Some("k-three"))
        .await
        .expect_err("4 deadlocks");
    assert_eq!(status.code(), tonic::Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "exactly 4 attempts");
    assert_eq!(w.project_count().await, 0);
    assert_eq!(support::count_claims(&w.pool).await, 0);
}

/// 1205 once: `UNAVAILABLE` at once, with no retry — the second injected error
/// stays unused.
#[tokio::test]
async fn a_lock_wait_timeout_answers_unavailable_with_no_retry() {
    let w = world("pdb_dl_1205", &[1205, 1213]).await;
    let status = w
        .register_as(CLAIM_PATH, "Waited", U1, Some("k-1205"))
        .await
        .expect_err("1205");
    assert_eq!(status.code(), tonic::Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "no retry after 1205");
    assert_eq!(w.project_count().await, 0);
}

/// The same budget on `RenameProject`: one transaction, retried whole
/// (`ArchiveProject` and `UnarchiveProject` take the same `retrying` path in
/// `service.rs`).
#[tokio::test]
async fn rename_retries_a_deadlock_too() {
    let plain = World::fresh("pdb_dl_rename").await;
    plain
        .register_as(CLAIM_PATH, "Subject", U1, None)
        .await
        .expect("register");
    let w = World {
        db: ProjectDb::with_injected(plain.pool.clone(), [1213, 1213, 1213, 1213, 1213, 1213]),
        pool: plain.pool.clone(),
    };
    let renamed = w
        .rename_as(CLAIM_PATH, "local/okapi-renamed", 1, U1, None)
        .await;
    assert_eq!(
        renamed.expect_err("4 deadlocks").code(),
        tonic::Code::Unavailable
    );
    w.rename_as(CLAIM_PATH, "local/okapi-renamed", 1, U1, None)
        .await
        .expect("OK after two deadlocks");
    assert_eq!(w.db.injected_left(), 0);
}

// ---- SyncProjects and TouchProjects (yaadgaar #1238) -------------------------
//
// `sync_as` and `touch_projects` each wrap the WHOLE transaction in `retrying`
// (src/write/sync.rs, src/service.rs). The cases below put the injected engine
// error inside that transaction, after `begin`, so a refused attempt is a real
// rollback and the retry is the production one.

use tonic::Code;
use yadgar_project_db::pb::yadgar::project::v1::{DeclaredGrant, DeclaredProject, GrantLevel};

const SR: &str = "okapi-d1e3";
const SP1: &str = "okapi-d1e3/one";
const SP2: &str = "okapi-d1e3/two";
const SP3: &str = "okapi-d1e3/three";
const SREPO: &str = "okapi-d1e3/registry";
const ADMINS: &str = "yadgar:team:administrators";
const READERS: &str = "yadgar:team:readers";

fn grant(team: &str, level: GrantLevel) -> DeclaredGrant {
    DeclaredGrant {
        team_id: team.into(),
        level: level as i32,
    }
}

fn sync_root(grants: Vec<DeclaredGrant>) -> DeclaredProject {
    let mut d = support::declared(SR, "okapi", SREPO);
    d.grants = grants;
    d
}

fn sync_project(path: &str, grants: Vec<DeclaredGrant>) -> DeclaredProject {
    let mut d = support::declared(path, &format!("name of {path}"), &format!("{path}-repo"));
    d.grants = grants;
    d
}

/// The state a first sync stores: a root granting `ADMINS`, three projects, and
/// a grant on the third.
async fn seeded(name: &str, errors: &[u16]) -> World {
    let plain = World::fresh(name).await;
    plain
        .sync(
            &[sync_root(vec![grant(ADMINS, GrantLevel::ReadWrite)])],
            &[
                sync_project(SP1, vec![]),
                sync_project(SP2, vec![]),
                sync_project(SP3, vec![grant(READERS, GrantLevel::Read)]),
            ],
            false,
        )
        .await
        .expect("first sync");
    World {
        db: ProjectDb::with_injected(plain.pool.clone(), errors.iter().copied()),
        pool: plain.pool,
    }
}

/// The second declaration: `SP3` dropped (archived, its grant deleted), `SP2`
/// renamed, the root's grant unchanged.
async fn resync(
    w: &World,
) -> Result<yadgar_project_db::pb::yadgar::project::v1::SyncProjectsResponse, tonic::Status> {
    let mut renamed = sync_project(SP2, vec![]);
    renamed.display_name = "renamed two".into();
    w.sync(
        &[sync_root(vec![grant(ADMINS, GrantLevel::ReadWrite)])],
        &[sync_project(SP1, vec![]), renamed],
        false,
    )
    .await
}

/// 1213 twice, then a clean attempt: the sync answers OK and the declared set
/// is applied once — the archive flip and the grant delete each happen once,
/// so `SP3` moves one version, not three.
#[tokio::test]
async fn sync_two_deadlocks_then_a_commit_applies_the_set_once() {
    let w = seeded("pdb_dl_sync_two", &[1213, 1213]).await;
    let before = w.org_rows().await;
    let r = resync(&w).await.expect("OK after two deadlocks");
    assert_eq!(w.db.injected_left(), 0);
    assert_eq!(
        (r.archived, r.updated, r.grants_deleted),
        (1, 1, 1),
        "{r:?}"
    );
    let after = w.org_rows().await;
    let version = |rows: &[(String, i8, u64, String, Option<String>)], path: &str| {
        rows.iter().find(|row| row.0 == path).expect("row").2
    };
    assert_eq!(
        version(&after, SP3),
        version(&before, SP3) + 1,
        "archived once"
    );
    assert_eq!(
        version(&after, SP2),
        version(&before, SP2) + 1,
        "renamed once"
    );
    assert_eq!(
        w.stored_status(SP3).await,
        yadgar_project_db::pb::yadgar::project::v1::ProjectStatus::Archived as i8,
        "SP3 archived"
    );
    assert_eq!(
        w.grant_rows().await,
        vec![(
            SR.to_string(),
            ADMINS.to_string(),
            GrantLevel::ReadWrite as i8
        )]
    );
}

/// 1213 on all four attempts: `UNAVAILABLE`, and the stored set is exactly as
/// the first sync left it. A fifth injected error stays unused.
#[tokio::test]
async fn sync_four_deadlocks_answer_unavailable_and_change_nothing() {
    let w = seeded("pdb_dl_sync_four", &[1213, 1213, 1213, 1213, 1213]).await;
    let (orgs, grants) = (w.org_rows().await, w.grant_rows().await);
    let status = resync(&w).await.expect_err("4 deadlocks");
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "exactly 4 attempts");
    assert_eq!(w.org_rows().await, orgs);
    assert_eq!(w.grant_rows().await, grants);
}

/// 1205 once: `UNAVAILABLE` at once, with no retry, and nothing changed.
#[tokio::test]
async fn sync_a_lock_wait_timeout_answers_unavailable_with_no_retry() {
    let w = seeded("pdb_dl_sync_1205", &[1205, 1213]).await;
    let (orgs, grants) = (w.org_rows().await, w.grant_rows().await);
    let status = resync(&w).await.expect_err("1205");
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "no retry after 1205");
    assert_eq!(w.org_rows().await, orgs);
    assert_eq!(w.grant_rows().await, grants);
}

const SEEN: i64 = 1_800_000_000;

async fn touched(name: &str, errors: &[u16]) -> World {
    let plain = World::fresh(name).await;
    plain
        .register_as(CLAIM_PATH, "Touched", U1, None)
        .await
        .expect("register");
    World {
        db: ProjectDb::with_injected(plain.pool.clone(), errors.iter().copied()),
        pool: plain.pool,
    }
}

/// 1213 twice, then a clean attempt: the flush answers OK and the moment lands.
#[tokio::test]
async fn touch_two_deadlocks_then_a_commit_answers_ok() {
    let w = touched("pdb_dl_touch_two", &[1213, 1213]).await;
    assert_eq!(w.stored_last_seen_at(CLAIM_PATH).await, None);
    w.touch(&[CLAIM_PATH], SEEN)
        .await
        .expect("OK after two deadlocks");
    assert_eq!(w.db.injected_left(), 0);
    assert_eq!(w.stored_last_seen_at(CLAIM_PATH).await, Some(SEEN));
}

/// 1213 on all four attempts: `UNAVAILABLE`, nothing stored, four attempts.
#[tokio::test]
async fn touch_four_deadlocks_answer_unavailable_and_store_nothing() {
    let w = touched("pdb_dl_touch_four", &[1213, 1213, 1213, 1213, 1213]).await;
    let status = w.touch(&[CLAIM_PATH], SEEN).await.expect_err("4 deadlocks");
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "exactly 4 attempts");
    assert_eq!(w.stored_last_seen_at(CLAIM_PATH).await, None);
}

/// 1205 once: `UNAVAILABLE` at once, with no retry.
#[tokio::test]
async fn touch_a_lock_wait_timeout_answers_unavailable_with_no_retry() {
    let w = touched("pdb_dl_touch_1205", &[1205, 1213]).await;
    let status = w.touch(&[CLAIM_PATH], SEEN).await.expect_err("1205");
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "no retry after 1205");
    assert_eq!(w.stored_last_seen_at(CLAIM_PATH).await, None);
}
