//! PX2: owner archive and unarchive (ADR-1785, OQ7). Status-only, version
//! moves, idempotent, owned rows only.

mod support;
use support::*;

use yadgar_project_db::pb::yadgar::project::v1::{ProjectKind, ProjectStatus};

const MAX: &str = U1;

async fn world(name: &str) -> World {
    World::fresh(name).await
}

#[tokio::test]
async fn archive_then_unarchive_moves_status_and_version() {
    let w = world("project_db_px2_archive_cycle").await;
    let id = w.own("local/notes", MAX).await;
    // Version 2, as the criterion states it, written straight in.
    sqlx::query("UPDATE project SET version = 2 WHERE id = ?")
        .bind(&id)
        .execute(&w.pool)
        .await
        .expect("pin version 2");
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Active as i8, 2));

    let r = w.archive_as("local/notes", 2, MAX).await.expect("archive");
    assert_eq!(r.meta.expect("m").version, 3);
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Archived as i8, 3));

    let r = w
        .unarchive_as("local/notes", 3, MAX)
        .await
        .expect("unarchive");
    assert_eq!(r.meta.expect("m").version, 4);
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Active as i8, 4));
}

#[tokio::test]
async fn archiving_an_archived_row_answers_it_unchanged() {
    let w = world("project_db_px2_archive_idem").await;
    let id = w.own("local/notes", MAX).await;
    w.archive_as("local/notes", 1, MAX).await.expect("archive");
    // A retry carrying the version it read before the first archive.
    let r = w.archive_as("local/notes", 1, MAX).await.expect("again");
    assert_eq!(r.meta.expect("m").version, 2);
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Archived as i8, 2));
    let r = w
        .unarchive_as("local/notes", 2, MAX)
        .await
        .expect("unarchive");
    assert_eq!(r.meta.expect("m").version, 3);
    let r = w
        .unarchive_as("local/notes", 2, MAX)
        .await
        .expect("unarchive again");
    assert_eq!(r.meta.expect("m").version, 3);
}

#[tokio::test]
async fn a_stale_version_is_refused() {
    let w = world("project_db_px2_archive_version").await;
    let id = w.own("local/notes", MAX).await;
    let err = w
        .archive_as("local/notes", 9, MAX)
        .await
        .expect_err("stale");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Active as i8, 1));
}

#[tokio::test]
async fn an_archived_row_repeats_as_archived_and_refuses_a_rename() {
    let w = world("project_db_px2_archive_repeat").await;
    let id = w.own("local/notes", MAX).await;
    w.archive_as("local/notes", 1, MAX).await.expect("archive");
    let r = w
        .register_kind("local/notes", ProjectKind::Local, MAX, None)
        .await
        .expect("repeat");
    assert!(r.existed);
    assert_eq!(r.status, ProjectStatus::Archived as i32);
    assert_eq!(r.meta.expect("m").id, id);
    assert_eq!(
        w.row_state(&id).await.0,
        ProjectStatus::Archived as i8,
        "not unarchived"
    );
    let err = w
        .rename_as("local/notes", "local/other", 2, MAX, None)
        .await
        .expect_err("archived");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
}

#[tokio::test]
async fn an_org_row_is_archived_only_by_the_seeder() {
    let w = world("project_db_px2_archive_org").await;
    w.sync(
        &[declared("acme", "acme", "acme/gitops")],
        &[declared("acme/x", "x", "acme/x")],
        false,
    )
    .await
    .expect("seed");
    // THE WHOLE MESSAGE, spelled out here rather than read from the constant
    // under test (ADR-0573), and the same for both verbs: PX6 copies it.
    const SEEDER_ONLY: &str = "an organisation project is archived and unarchived only by the seeder (ADR-0934): it archives one when the GitOps declaration stops naming it, through SyncProjects (ADR-0705, ADR-0936). Change that repository's seeder.registry instead";
    let err = w.archive_as("acme/x", 1, MAX).await.expect_err("org");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(err.message(), SEEDER_ONLY);
    let err = w.unarchive_as("acme/x", 1, MAX).await.expect_err("org");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(err.message(), SEEDER_ONLY);
    assert_eq!(w.active_org_paths().await, vec!["acme", "acme/x"]);
}

#[tokio::test]
async fn another_user_archiving_maxs_row_is_not_found() {
    let w = world("project_db_px2_archive_foreign").await;
    let id = w.own("local/notes", MAX).await;
    let err = w
        .archive_as("local/notes", 1, U2)
        .await
        .expect_err("foreign");
    assert_eq!(err.code(), tonic::Code::NotFound);
    let err = w
        .unarchive_as("local/notes", 1, U2)
        .await
        .expect_err("foreign");
    assert_eq!(err.code(), tonic::Code::NotFound);
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Active as i8, 1));
}
