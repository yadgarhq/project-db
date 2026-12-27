//! The claim sweep under concurrency (stage B2, ADR-1722 BGQ10, ADR-1616).
//!
//! Both suites release their racers from one `tokio::sync::Barrier` on a
//! multi-thread runtime, for 6 rounds, with `innodb_lock_wait_timeout` 2, as
//! `tests/concurrency.rs` does.
//!
//! **NO `SKIP LOCKED` ON THIS ENGINE.** ADR-1849's "a batch cut short by SKIP
//! LOCKED ends the pass ok" is the PostgreSQL arm's rule. The MariaDB batch is
//! the plan's range `DELETE` with `FORCE INDEX`, which waits on a row a peer
//! holds instead of skipping it, and finds that row gone once the peer commits.
//! The first suite below is the case a skip would cover: four replicas over
//! the same old rows, every pass `ok`, no row deleted twice, none left.

mod support;

use std::collections::HashMap;
use std::sync::Arc;

use support::{age_claim, count_claims, seed_claims, World};
use tokio::sync::Barrier;
use yadgar_project_db::sweep::{self, ClaimBatch};
use yadgar_sweep::{run_pass, Outcome};

const ROUNDS: usize = 6;
const LOCK_WAIT_SECS: u32 = 2;

/// Four sweepers in four connections over the same 5,000 old rows: every
/// round ends with no old row, every sweeper answers `ok`, and the deleted
/// counts sum to 5,000.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_replicas_sweep_the_same_rows_and_all_end_ok() {
    let w = World::lock_wait("pdb_claim_race4", 8, LOCK_WAIT_SECS).await;
    for round in 0..ROUNDS {
        seed_claims(&w.pool, &format!("r{round}-"), 5000, 31).await;
        let barrier = Arc::new(Barrier::new(4));
        let mut racers = Vec::new();
        for _ in 0..4 {
            let (pool, barrier) = (w.pool.clone(), barrier.clone());
            racers.push(tokio::spawn(async move {
                barrier.wait().await;
                run_pass(&pool, &sweep::spec(30).expect("spec"), &ClaimBatch).await
            }));
        }
        let mut deleted = 0;
        for racer in racers {
            let report = racer.await.expect("racer");
            assert_eq!(report.outcome, Outcome::Ok, "round {round}: {report:?}");
            deleted += report.deleted;
        }
        assert_eq!(deleted, 5000, "round {round}");
        assert_eq!(count_claims(&w.pool).await, 0, "round {round}");
    }
}

/// 200 claims aged past the window; a sweep pass and a repeat of each key's
/// `RegisterProject` race behind one barrier, for 6 rounds. Every repeat
/// answers the first answer (a replay, or a new write: `RegisterProject` of the
/// caller's own existing path answers that row, ADR-1767) or `UNAVAILABLE`
/// (ADR-1616); none answers `INTERNAL` or `ABORTED`. A further repeat of each
/// key answers the same project again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_at_the_window_edge_replays_or_is_new_never_internal() {
    let w = Arc::new(World::lock_wait("pdb_claim_edge", 12, LOCK_WAIT_SECS).await);
    for round in 0..ROUNDS {
        let mut first = HashMap::new();
        for i in 0..200 {
            let key = format!("r{round}-k{i}");
            let path = format!("local/edge-r{round}-{i}");
            let made = w
                .register_keyed(&path, "Edge", &key)
                .await
                .expect("first register");
            first.insert(key.clone(), (path, made.meta.expect("meta").id));
            age_claim(&w.pool, &key, 31).await;
        }

        let barrier = Arc::new(Barrier::new(201));
        let pool = w.pool.clone();
        let b = barrier.clone();
        let sweeping = tokio::spawn(async move {
            b.wait().await;
            run_pass(&pool, &sweep::spec(30).expect("spec"), &ClaimBatch).await
        });
        let mut repeats = Vec::new();
        for (key, (path, _)) in first.clone() {
            let (w, barrier) = (w.clone(), barrier.clone());
            repeats.push(tokio::spawn(async move {
                barrier.wait().await;
                let answer = w.register_keyed(&path, "Edge", &key).await;
                (key, answer)
            }));
        }
        for repeat in repeats {
            let (key, answer) = repeat.await.expect("repeat");
            match answer {
                Ok(made) => assert_eq!(
                    made.meta.expect("meta").id,
                    first[&key].1,
                    "round {round}, key {key}"
                ),
                Err(status) => assert_eq!(
                    status.code(),
                    tonic::Code::Unavailable,
                    "round {round}, key {key}: {status:?}"
                ),
            }
        }
        let report = sweeping.await.expect("sweep");
        assert!(
            matches!(report.outcome, Outcome::Ok | Outcome::Deadlock),
            "round {round}: {report:?}"
        );

        for (key, (path, original)) in &first {
            let again = w
                .register_keyed(path, "Edge", key)
                .await
                .unwrap_or_else(|s| panic!("round {round}, key {key}: {s:?}"));
            assert_eq!(
                &again.meta.expect("meta").id,
                original,
                "round {round}, key {key}"
            );
        }
    }
}
