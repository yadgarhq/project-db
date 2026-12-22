//! PX2: `RenameProject` for owned rows (ADR-1784, R6 (4)). The id stays, the
//! old name stays as an alias of the same owner, and `version` moves (D8).

mod support;
use support::*;

use yadgar_project_db::pb::yadgar::project::v1::ProjectStatus;

const MAX: &str = U1;

async fn world(name: &str) -> World {
    World::fresh(name).await
}

/// Max's `m-agahi/old`, moved to version 3 the way a real row gets there.
async fn at_version_3(w: &World) -> String {
    let id = w.own("m-agahi/old", MAX).await;
    w.archive_as("m-agahi/old", 1, MAX).await.expect("archive");
    w.unarchive_as("m-agahi/old", 2, MAX)
        .await
        .expect("unarchive");
    assert_eq!(w.row_state(&id).await.1, 3);
    id
}

#[tokio::test]
async fn a_rename_keeps_the_id_bumps_the_version_and_keeps_the_old_name_as_an_alias() {
    let w = world("project_db_px2_rename").await;
    let id = at_version_3(&w).await;
    let r = w
        .rename_as("m-agahi/old", "m-agahi/new", 3, MAX, None)
        .await
        .expect("rename");
    let meta = r.meta.expect("meta");
    assert_eq!(meta.id, id);
    assert_eq!(meta.version, 4);
    assert_eq!(w.row_state(&id).await.1, 4);

    let r = w
        .resolve_for("m-agahi/old", Some(MAX))
        .await
        .expect("old name");
    assert_eq!(r.id, id);
    assert!(r.via_alias);
    assert_eq!(r.resolved_path, "m-agahi/new");
    let r = w
        .resolve_for("m-agahi/new", Some(MAX))
        .await
        .expect("new name");
    assert_eq!(r.id, id);
    assert!(!r.via_alias);
    // The alias belongs to Max: another user does not see it.
    assert!(w.resolve_for("m-agahi/old", Some(U2)).await.is_err());
}

#[tokio::test]
async fn another_user_renaming_maxs_row_is_not_found() {
    let w = world("project_db_px2_rename_foreign").await;
    // The answer before Max's row exists: what an absent name gets.
    let absent = w
        .rename_as("m-agahi/old", "m-agahi/new", 1, U2, None)
        .await
        .expect_err("nothing there");
    let id = w.own("m-agahi/old", MAX).await;
    let err = w
        .rename_as("m-agahi/old", "m-agahi/new", 1, U2, None)
        .await
        .expect_err("not in u2's set");
    assert_eq!(err.code(), tonic::Code::NotFound);
    assert_eq!(
        err.message(),
        absent.message(),
        "a foreign row answers exactly as an absent one, so it discloses nothing"
    );
    assert_eq!(w.row_state(&id).await.1, 1);
    assert_eq!(w.alias_count().await, 0);
}

#[tokio::test]
async fn an_org_row_is_never_renamed() {
    let w = world("project_db_px2_rename_org").await;
    w.sync(
        &[declared("acme", "acme", "acme/gitops")],
        &[declared("acme/x", "x", "acme/x")],
        false,
    )
    .await
    .expect("seed");
    let err = w
        .rename_as("acme/x", "acme/y", 1, MAX, None)
        .await
        .expect_err("org row");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(w.row_count("acme/x").await, 1);
}

#[tokio::test]
async fn an_archived_row_is_not_renamed() {
    let w = world("project_db_px2_rename_archived").await;
    w.own("local/notes", MAX).await;
    w.archive_as("local/notes", 1, MAX).await.expect("archive");
    let err = w
        .rename_as("local/notes", "local/notes2", 2, MAX, None)
        .await
        .expect_err("archived");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(err.message().contains("unarchive"), "{}", err.message());
}

#[tokio::test]
async fn a_stale_version_is_refused_and_changes_nothing() {
    let w = world("project_db_px2_rename_version").await;
    let id = w.own("m-agahi/old", MAX).await;
    let err = w
        .rename_as("m-agahi/old", "m-agahi/new", 7, MAX, None)
        .await
        .expect_err("stale");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert_eq!(w.row_state(&id).await, (ProjectStatus::Active as i8, 1));
    assert_eq!(w.alias_count().await, 0);
}

#[tokio::test]
async fn a_rename_keeps_the_class() {
    let w = world("project_db_px2_rename_class").await;
    w.own("local/notes", MAX).await;
    w.own("m-agahi/repo", MAX).await;
    for (from, to) in [
        ("local/notes", "m-agahi/notes"),
        ("m-agahi/repo", "local/repo"),
    ] {
        let err = w
            .rename_as(from, to, 1, MAX, None)
            .await
            .expect_err("class");
        assert_eq!(err.code(), tonic::Code::InvalidArgument, "{from} -> {to}");
    }
}

#[tokio::test]
async fn a_rename_into_a_seeded_root_is_reserved() {
    let w = world("project_db_px2_rename_reserved").await;
    w.sync(
        &[declared("quinyx", "quinyx", "yadgarhq/argocd")],
        &[],
        false,
    )
    .await
    .expect("root");
    w.own("m-agahi/repo", MAX).await;
    let err = w
        .rename_as("m-agahi/repo", "quinyx/repo", 1, MAX, None)
        .await
        .expect_err("reserved");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(
        err.message().starts_with("PROJECT_NAMESPACE_RESERVED:"),
        "{}",
        err.message()
    );
}

#[tokio::test]
async fn a_rename_onto_another_own_name_or_alias_is_taken() {
    let w = world("project_db_px2_rename_taken").await;
    w.own("m-agahi/a", MAX).await;
    let b = w.own("m-agahi/b", MAX).await;
    w.seed_owned_alias("m-agahi/b-old", &b, MAX).await;
    for to in ["m-agahi/b", "M-AGAHI/b-old"] {
        let err = w
            .rename_as("m-agahi/a", to, 1, MAX, None)
            .await
            .expect_err("taken");
        assert_eq!(err.code(), tonic::Code::AlreadyExists, "{to}");
    }
    // Another user's name is not Max's business.
    w.own("m-agahi/c", U2).await;
    w.rename_as("m-agahi/a", "m-agahi/c", 1, MAX, None)
        .await
        .expect("u2's name does not block Max");
}

#[tokio::test]
async fn a_rename_back_onto_its_own_alias_reclaims_it() {
    let w = world("project_db_px2_rename_back").await;
    let id = w.own("m-agahi/old", MAX).await;
    w.rename_as("m-agahi/old", "m-agahi/new", 1, MAX, None)
        .await
        .expect("forth");
    w.rename_as("m-agahi/new", "m-agahi/old", 2, MAX, None)
        .await
        .expect("back");
    let r = w
        .resolve_for("m-agahi/old", Some(MAX))
        .await
        .expect("live again");
    assert_eq!(r.id, id);
    assert!(!r.via_alias);
    let r = w
        .resolve_for("m-agahi/new", Some(MAX))
        .await
        .expect("now an alias");
    assert!(r.via_alias);
    assert_eq!(w.alias_count().await, 1);
}

#[tokio::test]
async fn a_case_only_rename_adds_no_alias() {
    let w = world("project_db_px2_rename_case").await;
    let id = w.own("m-agahi/Repo", MAX).await;
    w.rename_as("m-agahi/Repo", "m-agahi/repo", 1, MAX, None)
        .await
        .expect("case");
    assert_eq!(w.alias_count().await, 0);
    let got = w.get_for("m-agahi/repo", Some(MAX)).await.expect("get");
    assert_eq!(got.path, "m-agahi/repo");
    assert_eq!(got.meta.expect("m").id, id);
}

#[tokio::test]
async fn a_rename_replays_under_its_key() {
    let w = world("project_db_px2_rename_replay").await;
    w.own("m-agahi/old", MAX).await;
    let first = w
        .rename_as("m-agahi/old", "m-agahi/new", 1, MAX, Some("rk"))
        .await
        .expect("first");
    let again = w
        .rename_as("m-agahi/old", "m-agahi/new", 1, MAX, Some("rk"))
        .await
        .expect("replay");
    assert_eq!(first, again);
}

#[tokio::test]
async fn only_project_may_rename() {
    let w = world("project_db_px2_rename_caller").await;
    w.own("m-agahi/old", MAX).await;
    let err =
        w.db.rename_as(
            Some("gateway-caller"),
            yadgar_project_db::pb::yadgar::project::v1::RenameProjectRequest {
                idempotency: None,
                scope: w.scope("", MAX),
                from_path: "m-agahi/old".into(),
                to_path: "m-agahi/new".into(),
                expect_version: 1,
            },
            yadgar_dial::Deadline::none(),
        )
        .await
        .expect_err("not project");
    assert_eq!(err.code(), tonic::Code::PermissionDenied);
}
