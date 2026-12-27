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
