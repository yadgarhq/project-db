//! `SyncProjects` and MariaDB 1020 (`ER_CHECKREAD`, yaadgaar #1443).
//!
//! Under `innodb_snapshot_isolation=ON` (the default from MariaDB 11.6) a write
//! to a row another transaction committed after this transaction's read view
//! raises 1020 (SQLSTATE HY000). `SyncProjects` reads the org rows plainly and
//! then `UPDATE`s them, and `TouchProjects` takes no sentinel, so a touch can
//! commit on an org row in between. Two halves:
//!
//! 1. the sync runs at READ COMMITTED, so there is no read view to go stale;
//! 2. a residual 1020 is contention under ADR-1616's 1213 policy: 3 retries,
//!    then `UNAVAILABLE`, never `INTERNAL`.

mod support;
use support::*;

use std::time::Duration;

use tonic::Code;
use yadgar_project_db::service::ProjectDb;

const R: &str = "quokka-3e90";
const P1: &str = "quokka-3e90/one";
const REPO: &str = "quokka-3e90/registry";

fn declaration(name: &str) -> Vec<yadgar_project_db::pb::yadgar::project::v1::DeclaredProject> {
    vec![declared(P1, name, &format!("{P1}-repo"))]
}

/// **THE INTERLEAVING IS FORCED.** A second transaction updates the org row
/// (what a `TouchProjects` flush does) and holds it uncommitted. The sync's
/// plain reads do not block on it, so they see the row as it was; the sync's
/// `UPDATE` then waits on the row lock. The commit lands while the `UPDATE` is
/// parked, which is the window. At REPEATABLE READ the `UPDATE` then raises
/// 1020 and the sync answers `INTERNAL "storage error"`.
///
/// **THE MUTATION**: put `conn.begin()` back in `sync_once` and this test fails
/// with that `INTERNAL`.
#[tokio::test]
async fn a_touch_committing_between_the_sync_read_and_its_update_does_not_fail_the_sync() {
    let w = World::fresh("project_db_sync_isolation_touch").await;
    let roots = [declared(R, "quokka", REPO)];
    w.sync(&roots, &declaration("first"), false)
        .await
        .expect("seed");

    let mut blocker = w.pool.begin().await.expect("begin");
    sqlx::query("UPDATE project SET last_seen_at = FROM_UNIXTIME(?) WHERE path = ?")
        .bind(1_700_000_000_i64)
        .bind(P1)
        .execute(&mut *blocker)
        .await
        .expect("hold the row");

    let projects = declaration("second");
    let sync = w.sync(&roots, &projects, false);
    let release = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        blocker.commit().await.expect("release the row");
    };
    let (outcome, ()) = tokio::join!(sync, release);

    let response = outcome.expect("a row a touch committed meanwhile is not a failed sync");
    assert_eq!(response.updated, 1);
    assert_eq!(w.get(P1).await.unwrap().display_name, "second");
}

/// A residual 1020 runs the whole transaction again: two refused attempts,
/// then a commit.
#[tokio::test]
async fn a_snapshot_conflict_is_retried_like_a_deadlock() {
    let plain = World::fresh("project_db_sync_1020_retry").await;
    let w = World {
        db: ProjectDb::with_injected(plain.pool.clone(), [1020, 1020]),
        pool: plain.pool.clone(),
    };
    w.sync(&[declared(R, "quokka", REPO)], &declaration("x"), false)
        .await
        .expect("OK after two snapshot conflicts");
    assert_eq!(w.db.injected_left(), 0);
    assert_eq!(w.org_rows().await.len(), 2);
}

/// 1020 on every attempt (1 try + 3 retries): `UNAVAILABLE`, nothing written.
#[tokio::test]
async fn a_snapshot_conflict_on_every_attempt_answers_unavailable() {
    let plain = World::fresh("project_db_sync_1020_budget").await;
    let w = World {
        db: ProjectDb::with_injected(plain.pool.clone(), [1020, 1020, 1020, 1020, 1020]),
        pool: plain.pool.clone(),
    };
    let status = w
        .sync(&[declared(R, "quokka", REPO)], &declaration("x"), false)
        .await
        .expect_err("4 snapshot conflicts");
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    assert_eq!(w.db.injected_left(), 1, "exactly 4 attempts");
    assert!(w.org_rows().await.is_empty());
}
