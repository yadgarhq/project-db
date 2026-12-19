//! A `RegisterProject` REPEAT (ADR-1767), pinned where `tests/registry.rs`
//! cannot reach: the isolation level the registration leaves behind on its
//! connection, the owner predicate against a row ADR-0954 would refuse today,
//! and the re-read after a lost INSERT race, forced rather than raced for.

mod support;
use support::*;

use std::time::Duration;

use sqlx::mysql::MySqlPoolOptions;
use yadgar_dial::Deadline;
use yadgar_project_db::pb::yadgar::common::v1::Visibility;
use yadgar_project_db::pb::yadgar::project::v1::ProjectStatus;
use yadgar_project_db::service::{ProjectDb, REGISTER_CALLER};

/// **READ COMMITTED BINDS THE REGISTRATION'S TRANSACTION AND NOTHING AFTER IT.**
/// `Pooled::begin_read_committed` runs `SET TRANSACTION` without `SESSION`, so
/// the next transaction on the same pooled connection runs at the server
/// default again. A pool of ONE connection makes "the next borrower" the
/// registration's own connection, deterministically.
///
/// **THE MUTATION**: `SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED`
/// in `src/pooled.rs`. Every registration still answers correctly, and every
/// later borrower of that connection silently runs at READ COMMITTED; this test
/// is what turns red.
#[tokio::test]
async fn a_registration_leaves_its_connection_at_repeatable_read() {
    let name = "project_db_repeat_isolation";
    let w = World::fresh(name).await;
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .test_before_acquire(true)
        .connect(&database_url(name))
        .await
        .expect("one-connection pool");
    let db = ProjectDb::new(pool.clone());

    let path = format!("local/{U1_SEG}/isolation");
    let req = w.registration(&path, "x", U1, None, default_source_repo(&path));
    db.register_as(Some(REGISTER_CALLER), req, Deadline::none())
        .await
        .expect("register");

    // THE ONLY CONNECTION, so this is the one the registration used.
    let mut conn = pool.acquire().await.expect("reacquire");
    let isolation: String = sqlx::query_scalar("SELECT @@transaction_isolation")
        .fetch_one(&mut *conn)
        .await
        .expect("isolation");
    assert_eq!(
        isolation, "REPEATABLE-READ",
        "the registration's READ COMMITTED outlived its transaction on the pooled connection"
    );
}

/// **A REPEAT IS THE CALLER'S OWN ROW, AND OWNERSHIP IS READ FROM THE ROW, NOT
/// FROM THE PATH.** Before ADR-0954 a private path could be registered by an
/// account other than the one its segment names, so a store can hold
/// `local/<U1>/…` owned by U2. U1 registering that path is not a repeat: the
/// answer is `uq_project_path`'s `ALREADY_EXISTS`, and it names no owner.
///
/// **THE MUTATION**: drop `AND owner_user_id = ?` (and its bind) from
/// `own_row`. U1 is then answered OK with U2's row.
#[tokio::test]
async fn a_legacy_row_under_the_callers_segment_owned_by_another_is_not_a_repeat() {
    let w = World::fresh("project_db_repeat_legacy_owner").await;
    let path = format!("local/{U1_SEG}/legacy");
    w.insert_class_row(&path, None, Some(U2))
        .await
        .expect("a legacy row owned by U2 under U1's segment");

    let err = w
        .register_as(&path, "mine?", U1, None)
        .await
        .expect_err("another account's row is not the caller's repeat");

    assert_eq!(err.code(), tonic::Code::AlreadyExists, "{err:?}");
    assert!(
        !err.message().contains(U2) && !err.message().contains(U2_SEG),
        "the refusal names the row's owner: {}",
        err.message()
    );
    assert_eq!(w.row_count(&path).await, 1);
}

/// **THE LOSER OF AN INSERT RACE WITH THE OWNER'S OWN REGISTRATION FINDS THE
/// WINNER'S ROW, AND THE INTERLEAVING IS FORCED.** A raw transaction inserts
/// the owner's row and does not commit. The registration's first `own_row`
/// cannot see an uncommitted row, so it misses; its INSERT then waits on
/// `uq_project_path`. The raw commit releases it with a duplicate key, and
/// only the re-read after the unique violation can turn that into OK.
///
/// The five hundred milliseconds follow `tests/touch.rs`: they bound how long
/// the test waits for the registration to park on the lock, not how narrow the
/// window is. Too short a wait makes the first `own_row` find the row, which
/// passes with or without the re-read — it can hide the mutation, never fail
/// correct code.
///
/// **THE MUTATION**: answer `ALREADY_EXISTS` after the unique violation without
/// the re-read, in `src/write/register.rs`. So does running the transaction at
/// REPEATABLE READ (`begin` instead of `begin_read_committed`): measured on
/// MariaDB 11.8, the re-read then returns the transaction's old snapshot, finds
/// nothing, and the answer is the same wrong `ALREADY_EXISTS`.
#[tokio::test]
async fn a_registration_that_loses_the_insert_race_answers_with_the_winners_row() {
    let w = World::fresh("project_db_repeat_forced_race").await;
    let path = format!("local/{U1_SEG}/race");
    let id = "yadgar:project:forced-race-winner";

    let mut winner = w.pool.begin().await.expect("begin");
    sqlx::query(
        "INSERT INTO project
           (id, version, path, display_name, status, source_repo, owner_user_id, visibility,
            created_by, updated_by)
         VALUES (?, 1, ?, 'winner', ?, NULL, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&path)
    .bind(ProjectStatus::Active as i8)
    .bind(U1)
    .bind(Visibility::Private as i8)
    .bind(U1)
    .bind(U1)
    .execute(&mut *winner)
    .await
    .expect("the winner's uncommitted row");

    let loser = w.register_as(&path, "loser", U1, None);
    let release = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        winner.commit().await.expect("commit the winner");
    };
    let (outcome, ()) = tokio::join!(loser, release);

    let meta = outcome
        .expect("the owner's lost race is a repeat, answered with the stored row")
        .meta
        .expect("meta");
    assert_eq!(meta.id, id);
    assert_eq!(meta.owner_user_id, U1);
    assert_eq!(w.row_count(&path).await, 1);
}
