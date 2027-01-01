//! The internal reason a refused owned-row write or a refused resolve carries
//! (yaadgaar 154, ruling (a)).
//!
//! `project` relays these refusals to its caller with their code and message
//! (ADR-1784, `SyncProjects`' contract) in a fresh status, and reads the reason
//! only for its log and counter. Every test here also pins the code, so the
//! reason adds a distinction for the logic tier and none for the caller.

mod support;
use support::*;

use tonic::Code;
use yadgar_telemetry::grpc::store_refusal::reason_of;
use yadgar_telemetry::pb::yadgar::common::v1::StoreRefusalReason;

const MAX: &str = U1;

fn refused<T: std::fmt::Debug>(got: Result<T, tonic::Status>, code: Code) -> StoreRefusalReason {
    let err = got.expect_err("the store must refuse");
    assert_eq!(err.code(), code, "{err:?}");
    reason_of(&err)
}

/// Catches: `owned::stale` built without the detail, or with another reason.
#[tokio::test]
async fn a_stale_owned_write_carries_version_moved_reason() {
    let w = World::fresh("project_db_reason_stale").await;
    w.own("m-agahi/old", MAX).await;
    let archive = refused(
        w.archive_as("m-agahi/old", 9, MAX).await,
        Code::FailedPrecondition,
    );
    let rename = refused(
        w.rename_as("m-agahi/old", "m-agahi/new", 7, MAX, None)
            .await,
        Code::FailedPrecondition,
    );
    assert_eq!(archive, StoreRefusalReason::VersionMoved);
    assert_eq!(rename, StoreRefusalReason::VersionMoved);
}

/// An organisation row is the seeder's (ADR-0934), and an archived row is not
/// renamed (ADR-1785): the caller can see the row and may not make this change.
///
/// Catches: a not-owned or archived refusal built without the detail, or
/// labelled VERSION_MOVED.
#[tokio::test]
async fn a_row_this_caller_may_not_change_carries_not_modifiable_reason() {
    let w = World::fresh("project_db_reason_readonly").await;
    w.sync(
        &[declared("acme", "acme", "acme/gitops")],
        &[declared("acme/x", "x", "acme/x")],
        false,
    )
    .await
    .expect("seed");
    w.own("local/notes", MAX).await;
    w.archive_as("local/notes", 1, MAX).await.expect("archive");

    for (label, got) in [
        (
            "archive an org row",
            refused(
                w.archive_as("acme/x", 1, MAX).await,
                Code::FailedPrecondition,
            ),
        ),
        (
            "unarchive an org row",
            refused(
                w.unarchive_as("acme/x", 1, MAX).await,
                Code::FailedPrecondition,
            ),
        ),
        (
            "rename an org row",
            refused(
                w.rename_as("acme/x", "acme/y", 1, MAX, None).await,
                Code::FailedPrecondition,
            ),
        ),
        (
            "rename an archived row",
            refused(
                w.rename_as("local/notes", "local/notes2", 2, MAX, None)
                    .await,
                Code::FailedPrecondition,
            ),
        ),
    ] {
        assert_eq!(got, StoreRefusalReason::NotModifiable, "{label}");
    }
}

/// Another user's row, and a path nothing up the chain registers, are not
/// found in this caller's scope.
///
/// Catches: `owned::target`'s or the resolve walk's NOT_FOUND built without the
/// detail.
#[tokio::test]
async fn a_row_out_of_scope_carries_not_found_in_scope_reason() {
    let w = World::fresh("project_db_reason_notfound").await;
    w.own("local/notes", MAX).await;
    for (label, got) in [
        (
            "archive another user's row",
            refused(w.archive_as("local/notes", 1, U2).await, Code::NotFound),
        ),
        (
            "rename another user's row",
            refused(
                w.rename_as("local/notes", "local/x", 1, U2, None).await,
                Code::NotFound,
            ),
        ),
        (
            "resolve an unregistered chain",
            refused(w.resolve("nobody-registered/thing").await, Code::NotFound),
        ),
    ] {
        assert_eq!(got, StoreRefusalReason::NotFoundInScope, "{label}");
    }
}
