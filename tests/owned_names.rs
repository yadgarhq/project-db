//! PX2 (`plans/projects-refactor-2026-12-22.md`, yaadgaar #1074): owned names.
//!
//! A name is unique among org rows and per owner among owned rows (ADR-1781),
//! resolution is per caller, a seeded namespace is reserved whole (R2), and a
//! sync refuses to put a root over user-owned names (OQ3).

mod support;
use support::*;

use yadgar_project_db::pb::yadgar::project::v1::{ProjectKind, ProjectStatus};

/// Max, in the plan's words.
const MAX: &str = U1;

async fn world(name: &str) -> World {
    World::fresh(name).await
}

fn code(r: &Result<impl std::fmt::Debug, tonic::Status>) -> tonic::Code {
    r.as_ref().expect_err("expected a refusal").code()
}

#[tokio::test]
async fn two_users_each_own_a_private_project_with_one_name() {
    let w = world("project_db_px2_two_owners").await;
    let max = w.own("torvalds/linux", MAX).await;
    let u2 = w.own("torvalds/linux", U2).await;
    assert_ne!(max, u2, "a second row with a different id");
    assert_eq!(w.row_count("torvalds/linux").await, 2);
}

#[tokio::test]
async fn an_org_name_declared_in_another_case_is_the_same_row() {
    let w = world("project_db_px2_org_case").await;
    let first = w
        .sync(
            &[declared("acme", "acme", "acme/gitops")],
            &[declared("acme/x", "x", "acme/x")],
            false,
        )
        .await
        .expect("first sync");
    assert_eq!(first.inserted, 2);
    let second = w
        .sync(
            &[declared("acme", "acme", "acme/gitops")],
            &[declared("ACME/x", "x", "acme/x")],
            false,
        )
        .await
        .expect("second sync");
    assert_eq!((second.inserted, second.unchanged), (0, 2));
    assert_eq!(w.row_count("acme/x").await, 1);
}

#[tokio::test]
async fn a_private_name_under_a_seeded_root_is_reserved_and_names_the_seeder() {
    let w = world("project_db_px2_reserved").await;
    w.sync(
        &[declared("quinyx", "quinyx", "yadgarhq/argocd")],
        &[],
        false,
    )
    .await
    .expect("seed the root");
    let err = w
        .register_kind("quinyx/foo", ProjectKind::Private, MAX, None)
        .await
        .expect_err("reserved");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(
        err.message().starts_with("PROJECT_NAMESPACE_RESERVED:"),
        "{}",
        err.message()
    );
    assert!(
        err.message().contains("yadgarhq/argocd"),
        "{}",
        err.message()
    );
    assert_eq!(w.row_count("quinyx/foo").await, 0);
}

#[tokio::test]
async fn an_exact_org_name_or_org_alias_is_reserved_too() {
    let w = world("project_db_px2_reserved_exact").await;
    // An org row whose root is NOT an active seeded root (archived), so only
    // the exact-name arm can refuse.
    w.sync(
        &[declared("acme", "acme", "acme/gitops")],
        &[declared("acme/x", "x", "acme/x")],
        false,
    )
    .await
    .expect("seed");
    w.seed_status("acme", ProjectStatus::Archived).await;
    let id = w
        .get_for("acme/x", None)
        .await
        .expect("org row")
        .meta
        .expect("meta")
        .id;
    w.seed_owned_alias("acme/old-x", &id, "").await;
    for name in ["acme/x", "ACME/old-x"] {
        let err = w
            .register_kind(name, ProjectKind::Private, MAX, None)
            .await
            .expect_err("reserved");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition, "{name}");
        assert!(
            err.message().starts_with("PROJECT_NAMESPACE_RESERVED:"),
            "{name}: {}",
            err.message()
        );
    }
    // An unrelated name under the archived root is not reserved.
    w.register_kind("acme/y", ProjectKind::Private, MAX, None)
        .await
        .expect("an archived root reserves nothing");
}

#[tokio::test]
async fn a_subgroup_name_registers() {
    let w = world("project_db_px2_subgroup").await;
    let r = w
        .register_kind("group/sub/repo", ProjectKind::Private, MAX, None)
        .await
        .expect("group/sub/repo");
    let meta = r.meta.expect("meta");
    assert_eq!(meta.owner_user_id, MAX);
    assert_eq!(
        meta.project_id, meta.id,
        "a project's own Meta.project_id is its id"
    );
    assert!(!r.existed);
    assert_eq!(r.status, ProjectStatus::Active as i32);
}

#[tokio::test]
async fn a_local_repeat_under_a_second_key_answers_the_same_row() {
    let w = world("project_db_px2_local_repeat").await;
    let first = w
        .register_kind("local/aws-work", ProjectKind::Local, MAX, Some("k1"))
        .await
        .expect("first");
    let second = w
        .register_kind("local/aws-work", ProjectKind::Local, MAX, Some("k2"))
        .await
        .expect("second");
    assert!(!first.existed);
    assert!(second.existed);
    assert_eq!(first.meta.expect("m").id, second.meta.expect("m").id);
}

#[tokio::test]
async fn a_name_that_does_not_fit_its_kind_is_invalid() {
    let w = world("project_db_px2_grammar").await;
    for (name, kind) in [
        ("local/a/b", ProjectKind::Local),
        ("local/x", ProjectKind::Private),
        ("x", ProjectKind::Private),
        ("acme/x", ProjectKind::Local),
        ("acme/x", ProjectKind::Unspecified),
    ] {
        let r = w.register_kind(name, kind, MAX, None).await;
        assert_eq!(code(&r), tonic::Code::InvalidArgument, "{name} {kind:?}");
    }
    assert_eq!(w.project_count().await, 0);
}

#[tokio::test]
async fn an_org_kind_is_refused() {
    let w = world("project_db_px2_org_kind").await;
    let r = w.register_kind("acme/x", ProjectKind::Org, MAX, None).await;
    assert_eq!(code(&r), tonic::Code::FailedPrecondition);
    assert!(r.unwrap_err().message().contains("SyncProjects"));
    assert_eq!(w.project_count().await, 0);
}

#[tokio::test]
async fn an_empty_or_non_canonical_owner_registers_nothing() {
    let w = world("project_db_px2_owner_id").await;
    for user in ["", "yadgar:user:not-a-uuid"] {
        let r = w
            .register_kind("acme/x", ProjectKind::Private, user, None)
            .await;
        assert_eq!(code(&r), tonic::Code::InvalidArgument, "{user:?}");
    }
    assert_eq!(w.project_count().await, 0);
}

#[tokio::test]
async fn resolve_is_per_caller_and_no_scope_sees_org_rows_only() {
    let w = world("project_db_px2_resolve_per_caller").await;
    let _max = w.own("torvalds/linux", MAX).await;
    let u2 = w.own("torvalds/linux", U2).await;
    let r = w
        .resolve_for("torvalds/linux", Some(U2))
        .await
        .expect("u2 resolves its own");
    assert_eq!(r.id, u2);
    assert!(r.exact);
    let err = w
        .resolve_for("torvalds/linux", None)
        .await
        .expect_err("no scope");
    assert_eq!(err.code(), tonic::Code::NotFound);
}

#[tokio::test]
async fn get_is_per_caller() {
    let w = world("project_db_px2_get_per_caller").await;
    let max = w.own("torvalds/linux", MAX).await;
    let u2 = w.own("torvalds/linux", U2).await;
    let got = w.get_for("torvalds/linux", Some(MAX)).await.expect("max");
    assert_eq!(got.meta.expect("m").id, max);
    let got = w.get_for("torvalds/linux", Some(U2)).await.expect("u2");
    assert_eq!(got.meta.expect("m").id, u2);
    let err = w
        .get_for("torvalds/linux", None)
        .await
        .expect_err("no scope");
    assert_eq!(err.code(), tonic::Code::NotFound);
}

#[tokio::test]
async fn a_name_matching_an_org_row_and_an_own_row_is_refused_rather_than_picked() {
    let w = world("project_db_px2_ambiguous").await;
    w.register("acme/x").await; // an org row, written around the guards
    w.insert_class_row("acme/x", None, Some(MAX))
        .await
        .expect("an owned row of the same name, around the guards");
    let err = w
        .resolve_for("acme/x", Some(MAX))
        .await
        .expect_err("ambiguous");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    // Without Max's scope only the org row is in the set.
    w.resolve_for("acme/x", None).await.expect("org only");
}

#[tokio::test]
async fn a_sync_refuses_a_new_root_over_a_private_project_and_writes_nothing() {
    let w = world("project_db_px2_sync_root_guard").await;
    w.own("acme/tool", MAX).await;
    let before = w.project_count().await;
    let err = w
        .sync(&[declared("acme", "acme", "acme/gitops")], &[], false)
        .await
        .expect_err("root over a private name");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(err.message().contains("\"acme\""), "{}", err.message());
    assert!(
        err.message().contains("1 private project"),
        "{}",
        err.message()
    );
    assert!(
        !err.message().contains(MAX),
        "never the owner: {}",
        err.message()
    );
    assert_eq!(w.project_count().await, before);
}

#[tokio::test]
async fn a_sync_refuses_a_project_at_an_owned_alias_and_writes_nothing() {
    let w = world("project_db_px2_sync_alias_guard").await;
    let id = w.own("m-agahi/agahi.online", MAX).await;
    w.seed_owned_alias("maxagahi/scaleway", &id, MAX).await;
    let before = w.project_count().await;
    let err = w
        .sync(
            &[declared("maxagahi", "maxagahi", "yadgarhq/argocd")],
            &[declared(
                "maxagahi/scaleway",
                "scaleway",
                "maxagahi/scaleway",
            )],
            false,
        )
        .await
        .expect_err("a project at an owned alias");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(
        err.message().contains("maxagahi/scaleway"),
        "{}",
        err.message()
    );
    assert!(err.message().contains("1 alias"), "{}", err.message());
    assert_eq!(w.project_count().await, before);
}

#[tokio::test]
async fn a_local_name_does_not_block_a_root_and_does_not_resolve_under_it() {
    let w = world("project_db_px2_sync_local_ok").await;
    let local = w.own("local/aws-work", MAX).await;
    w.sync(
        &[declared("quinyx", "quinyx", "yadgarhq/argocd")],
        &[],
        false,
    )
    .await
    .expect("a local name is never under a root");
    let err = w
        .get_for("quinyx/aws-work", Some(MAX))
        .await
        .expect_err("no such project for Max");
    assert_eq!(err.code(), tonic::Code::NotFound);
    // ResolveProject soft-lands on the anchor (D52); it never answers Max's row.
    let r = w
        .resolve_for("quinyx/aws-work", Some(MAX))
        .await
        .expect("anchor");
    assert_ne!(r.id, local);
    assert_eq!(r.resolved_path, "quinyx");
    assert!(!r.exact);
}

#[tokio::test]
async fn every_listed_row_carries_its_kind() {
    let w = world("project_db_px2_list_kind").await;
    w.register("pangolin-7c21").await;
    w.own("acme/tool", MAX).await;
    w.own("local/notes", MAX).await;
    let rows = w.list("").await;
    let kinds: Vec<(String, i32)> = rows.iter().map(|p| (p.path.clone(), p.kind)).collect();
    assert_eq!(
        kinds,
        vec![
            ("acme/tool".to_string(), ProjectKind::Private as i32),
            ("local/notes".to_string(), ProjectKind::Local as i32),
            ("pangolin-7c21".to_string(), ProjectKind::Org as i32),
        ]
    );
    for p in &rows {
        let meta = p.meta.as_ref().expect("meta");
        assert_eq!(meta.project_id, meta.id, "{}", p.path);
    }
}

#[tokio::test]
async fn a_page_boundary_between_two_owners_of_one_name_skips_neither() {
    let w = world("project_db_px2_list_keyset").await;
    w.own("torvalds/linux", MAX).await;
    w.own("torvalds/linux", U2).await;
    w.own("zeta/z", MAX).await;
    let first = w.list_page("", None, 1, "").await.expect("page 1");
    let second = w
        .list_page("", None, 1, &first.next_page_token)
        .await
        .expect("page 2");
    let third = w
        .list_page("", None, 1, &second.next_page_token)
        .await
        .expect("page 3");
    let ids: std::collections::HashSet<String> = [first, second, third]
        .iter()
        .flat_map(|p| {
            p.projects
                .iter()
                .map(|r| r.meta.as_ref().expect("m").id.clone())
        })
        .collect();
    assert_eq!(ids.len(), 3, "every row once across the pages");
}

/// **AN ALIAS WHOSE OWNER IS NOT ITS PROJECT'S OWNER RESOLVES FOR NOBODY.** A
/// row like this is a store defect (every served write copies the row's
/// owner), so both read paths require the two to agree and fail closed.
#[tokio::test]
async fn an_alias_owned_by_someone_else_than_its_project_never_resolves() {
    let w = world("project_db_px2_alias_owner_mismatch").await;
    let max = w.own("m-agahi/repo", MAX).await;
    // An org-partition alias pointing at Max's row, and a U2 alias pointing at it.
    w.seed_owned_alias("m-agahi/org-spelling", &max, "").await;
    w.seed_owned_alias("m-agahi/u2-spelling", &max, U2).await;
    for alias in ["m-agahi/org-spelling", "m-agahi/u2-spelling"] {
        for user in [Some(MAX), Some(U2), None] {
            let r = w.resolve_for(alias, user).await;
            assert!(r.is_err(), "{alias} resolved for {user:?}: {r:?}");
            let g = w.get_for(alias, user).await;
            assert!(g.is_err(), "{alias} got for {user:?}");
        }
    }
}

/// **THE SENTINEL IS WHAT SERIALISES R2 AGAINST A SYNC.** A raw transaction
/// stands in for a sync: it holds `project_sync_lock` FOR UPDATE and inserts an
/// active root `acme` without committing. A register of `acme/x` must wait on
/// the sentinel, then see the committed root and refuse. Without
/// `owned::hold_off_syncs` it reads no root (READ COMMITTED does not see the
/// uncommitted row), inserts, and succeeds.
#[tokio::test]
async fn a_register_waits_for_a_concurrent_sync_and_then_sees_its_root() {
    use sqlx::Connection as _;
    let w = world("project_db_px2_sync_interleave").await;
    let mut raw = sqlx::MySqlConnection::connect(&database_url("project_db_px2_sync_interleave"))
        .await
        .expect("raw connection");
    let mut tx = raw.begin().await.expect("begin");
    sqlx::query("SELECT id FROM project_sync_lock WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *tx)
        .await
        .expect("sentinel");
    sqlx::query(
        "INSERT INTO project (id, version, path, display_name, status, source_repo, \
         owner_user_id, visibility, created_by, updated_by) \
         VALUES ('yadgar:project:acme-root', 1, 'acme', 'acme', 1, 'acme/gitops', NULL, 3, ?, ?)",
    )
    .bind(SEEDER)
    .bind(SEEDER)
    .execute(&mut *tx)
    .await
    .expect("root");

    let register = w.register_kind("acme/x", ProjectKind::Private, MAX, None);
    tokio::pin!(register);
    let waited = tokio::time::timeout(std::time::Duration::from_millis(500), &mut register).await;
    assert!(
        waited.is_err(),
        "the register finished while a sync held the sentinel: {waited:?}"
    );
    tx.commit().await.expect("commit the sync");
    let err = register.await.expect_err("the root committed first");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    assert!(
        err.message().starts_with("PROJECT_NAMESPACE_RESERVED:"),
        "{}",
        err.message()
    );
    assert_eq!(w.row_count("acme/x").await, 0);
}
