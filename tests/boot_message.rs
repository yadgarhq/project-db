//! What an operator reads when the boot refuses.
//!
//! `main` used to return `Result<(), Box<dyn Error>>`, and Rust prints a `main`
//! that returns `Err` with DEBUG: a `BootError` came out as its variant name —
//! `ObsoleteRequireTls`, `MigrationLockWait { .. }` — and even a sentence came
//! out quoted and escaped. `main` now calls `run()` and prints `Error: {e}` with
//! Display, which is what these tests hold: the sentence names the knob and says
//! what to set, which is the whole of what ADR-0569 asks a refusal to carry. `boot`'s unit tests prove the sentences
//! exist; only running the BINARY proves they reach the operator.
//!
//! No engine is needed: every case here is refused before anything connects.

use std::process::Command;

mod support;

/// Run the real binary with exactly `vars` in its environment, and return what
/// it printed to stderr. It must exit non-zero: these are all refusals.
fn refusal(vars: &[(&str, &str)]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_yadgar-project-db"))
        .env_clear()
        .envs(vars.iter().copied())
        .output()
        .expect("the test rig could not start the binary");
    assert!(
        !out.status.success(),
        "a refused boot must exit non-zero: {:?}",
        out.status
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    // PLAIN DISPLAY, NOT DEBUG OF A STRING. Rust prints `main`'s `Err` with
    // Debug, so even a refusal converted to its sentence arrived wrapped in
    // quotes with every inner quote escaped: `Error: "… is \"0\" …"`.
    let line = stderr
        .lines()
        .rfind(|l| l.starts_with("Error: "))
        .unwrap_or_else(|| panic!("no `Error: ` line on stderr: {stderr}"));
    assert!(
        !line.starts_with("Error: \"") && !line.contains("\\\""),
        "the refusal was printed as a Debug string: {line}"
    );
    stderr
}

/// An empty environment: `pool_config`'s first required knob refuses. This
/// module never read `DB_REQUIRE_TLS`, so there is no obsolete-key arm to reach.
#[test]
fn an_absent_knob_is_refused_with_its_sentence() {
    let stderr = refusal(&[]);
    assert!(
        stderr.contains("DB_HOST is NOT SET"),
        "the refusal must name the knob: {stderr}"
    );
    assert!(
        !stderr.contains("MissingKnob("),
        "the operator got the Debug variant, not the sentence: {stderr}"
    );
}

/// The migration lock's wait is read right after the pool's knobs, so a full
/// pool environment plus an unusable wait reaches that refusal and nothing
/// later. Its variant carries fields: Debug would print `MigrationLockWait {
/// value: "0", .. }` and name neither the variable nor the chart key.
#[test]
fn an_unusable_migration_lock_wait_is_refused_naming_the_variable_and_the_chart_key() {
    let stderr = refusal(&[
        ("DB_HOST", "engine.example.invalid"),
        ("DB_PORT", "13306"),
        ("DB_NAME", "project_fixture"),
        ("DB_USER", "project_fixture_user"),
        ("DB_MAX_CONNECTIONS", "4"),
        ("REPLICAS", "3"),
        ("DB_ENGINE_MAX_CONNECTIONS", "200"),
        ("DB_ENGINE_OPERATOR_RESERVE", "5"),
        ("DB_ACQUIRE_TIMEOUT_SECONDS", "25"),
        ("DB_IDLE_TIMEOUT_SECONDS", "600"),
        ("DB_MAX_LIFETIME_SECONDS", "1800"),
        ("DB_SSL_MODE", "verify-identity"),
        ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "0"),
    ]);
    assert!(
        stderr.contains("DB_MIGRATION_LOCK_TIMEOUT_SECONDS is"),
        "the refusal must name the variable: {stderr}"
    );
    assert!(
        stderr.contains("database.migrationLockTimeoutSeconds"),
        "the refusal must name the chart key: {stderr}"
    );
    assert!(
        !stderr.contains("MigrationLockWait"),
        "the operator got the Debug variant, not the sentence: {stderr}"
    );
}

/// A FULL environment MINUS one of the four pool-sizing knobs `yadgar-store`
/// v0.4.0 stopped defaulting (ledger C-DB2, ADR-0837, ADR-0849): the same
/// shape `an_unusable_migration_lock_wait_is_refused_naming_the_variable_and_the_chart_key`
/// already proves for the migration lock, parity for one of these. Reading
/// the operator's OUTPUT, not the enum, is what this binary-spawn rig
/// proves and a unit test on `BootError` cannot.
#[test]
fn an_unset_engine_operator_reserve_is_refused_naming_the_variable_and_the_chart_key() {
    let stderr = refusal(&[
        ("DB_HOST", "engine.example.invalid"),
        ("DB_PORT", "13306"),
        ("DB_NAME", "project_fixture"),
        ("DB_USER", "project_fixture_user"),
        ("DB_MAX_CONNECTIONS", "4"),
        ("REPLICAS", "3"),
        ("DB_ENGINE_MAX_CONNECTIONS", "200"),
        // DB_ENGINE_OPERATOR_RESERVE deliberately absent.
        ("DB_ACQUIRE_TIMEOUT_SECONDS", "25"),
        ("DB_IDLE_TIMEOUT_SECONDS", "600"),
        ("DB_MAX_LIFETIME_SECONDS", "1800"),
        ("DB_SSL_MODE", "verify-identity"),
        ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
        ("RETENTION_CLAIM_DAYS", "30"),
    ]);
    assert!(
        stderr.contains("DB_ENGINE_OPERATOR_RESERVE is NOT SET"),
        "the refusal must name the variable: {stderr}"
    );
    assert!(
        stderr.contains("database.engineOperatorReserve"),
        "the refusal must name the chart key: {stderr}"
    );
    assert!(
        !stderr.contains("MissingKnob("),
        "the operator got the Debug variant, not the sentence: {stderr}"
    );
}

/// A FULL environment with one of the four pool-sizing knobs SET but not a
/// whole number — parity with
/// `an_unset_engine_operator_reserve_is_refused_naming_the_variable_and_the_chart_key`
/// for the OTHER failure shape `BootError::Unparsable` reaches: present,
/// read, and unusable, rather than absent.
#[test]
fn a_malformed_acquire_timeout_is_refused_naming_itself_the_value_and_the_chart_key() {
    let stderr = refusal(&[
        ("DB_HOST", "engine.example.invalid"),
        ("DB_PORT", "13306"),
        ("DB_NAME", "project_fixture"),
        ("DB_USER", "project_fixture_user"),
        ("DB_MAX_CONNECTIONS", "4"),
        ("REPLICAS", "3"),
        ("DB_ENGINE_MAX_CONNECTIONS", "200"),
        ("DB_ENGINE_OPERATOR_RESERVE", "5"),
        ("DB_ACQUIRE_TIMEOUT_SECONDS", "not-a-number"),
        ("DB_IDLE_TIMEOUT_SECONDS", "600"),
        ("DB_MAX_LIFETIME_SECONDS", "1800"),
        ("DB_SSL_MODE", "verify-identity"),
        ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
        ("RETENTION_CLAIM_DAYS", "30"),
    ]);
    assert!(
        stderr.contains("DB_ACQUIRE_TIMEOUT_SECONDS is \"not-a-number\""),
        "the refusal must name the variable and the value: {stderr}"
    );
    assert!(
        stderr.contains("database.acquireTimeoutSeconds"),
        "the refusal must name the chart key: {stderr}"
    );
    assert!(
        !stderr.contains("Unparsable {"),
        "the operator got the Debug variant, not the sentence: {stderr}"
    );
}

/// ADR-1006: the five server limits have no compiled-in default, so a full
/// environment up to and including the listener's transport, MINUS one limit,
/// refuses the boot naming the variable AND the chart value that renders it.
/// The sentence is the operator's output, which only a spawned binary proves.
#[test]
fn an_absent_server_limit_is_refused_naming_the_variable_and_the_chart_key() {
    let base = [
        ("DB_HOST", "engine.example.invalid"),
        ("DB_PORT", "13306"),
        ("DB_NAME", "project_fixture"),
        ("DB_USER", "project_fixture_user"),
        ("DB_MAX_CONNECTIONS", "4"),
        ("REPLICAS", "3"),
        ("DB_ENGINE_MAX_CONNECTIONS", "200"),
        ("DB_ENGINE_OPERATOR_RESERVE", "5"),
        ("DB_ACQUIRE_TIMEOUT_SECONDS", "25"),
        ("DB_IDLE_TIMEOUT_SECONDS", "600"),
        ("DB_MAX_LIFETIME_SECONDS", "1800"),
        ("DB_SSL_MODE", "verify-identity"),
        ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
        ("RETENTION_CLAIM_DAYS", "30"),
        ("LISTEN_TLS_ENABLED", "0"),
        ("LISTEN_TLS_CLIENT_AUTH", "off"),
    ];
    let limits = [
        (
            "LISTEN_MAX_CONCURRENT_STREAMS",
            "server.limits.maxConcurrentStreams",
            "256",
        ),
        (
            "LISTEN_KEEPALIVE_INTERVAL_SECS",
            "server.limits.keepaliveIntervalSeconds",
            "30",
        ),
        (
            "LISTEN_KEEPALIVE_TIMEOUT_SECS",
            "server.limits.keepaliveTimeoutSeconds",
            "10",
        ),
        (
            "LISTEN_MAX_HEADER_LIST_BYTES",
            "server.limits.maxHeaderListBytes",
            "16384",
        ),
        (
            "LISTEN_MAX_CONNECTION_AGE_SECS",
            "server.limits.maxConnectionAgeSeconds",
            "1800",
        ),
    ];
    for (absent, chart_key, _) in limits {
        let mut vars = base.to_vec();
        vars.extend(
            limits
                .iter()
                .filter(|(k, _, _)| *k != absent)
                .map(|(k, _, v)| (*k, *v)),
        );
        let stderr = refusal(&vars);
        assert!(
            stderr.contains(absent),
            "the refusal must name the variable {absent}: {stderr}"
        );
        assert!(
            stderr.contains(chart_key),
            "the refusal must name the chart key {chart_key}: {stderr}"
        );
    }
}

/// `retention.claimDays` (stage B2, ADR-1841): unset, not a number, below 2
/// or above 3650 refuses the boot naming the variable and the chart key.
/// Read right after the migration lock's wait, so the pool's and the lock's
/// knobs are all this needs beside it.
#[test]
fn a_bad_claim_window_names_the_variable_and_the_chart_key() {
    for bad in [None, Some("x"), Some("1"), Some("3651")] {
        let mut vars = vec![
            ("DB_HOST", "engine.example.invalid"),
            ("DB_PORT", "13306"),
            ("DB_NAME", "project_fixture"),
            ("DB_USER", "project_fixture_user"),
            ("DB_MAX_CONNECTIONS", "4"),
            ("REPLICAS", "3"),
            ("DB_ENGINE_MAX_CONNECTIONS", "200"),
            ("DB_ENGINE_OPERATOR_RESERVE", "5"),
            ("DB_ACQUIRE_TIMEOUT_SECONDS", "11"),
            ("DB_IDLE_TIMEOUT_SECONDS", "600"),
            ("DB_MAX_LIFETIME_SECONDS", "1800"),
            ("DB_SSL_MODE", "verify-identity"),
            ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
        ];
        if let Some(value) = bad {
            vars.push(("RETENTION_CLAIM_DAYS", value));
        }
        let stderr = refusal(&vars);
        assert!(stderr.contains("RETENTION_CLAIM_DAYS"), "{bad:?}: {stderr}");
        assert!(stderr.contains("retention.claimDays"), "{bad:?}: {stderr}");
    }
}

/// yaadgaar #300 item 2 (ledger 590, 733): a listener certificate that cannot be read
/// refuses the boot naming the path AND the io reason, the reason exactly once.
/// The cause chain below the top `Display` must reach the operator.
#[test]
fn an_unreadable_listener_certificate_names_the_path_and_the_io_reason_once() {
    let missing = "/nonexistent-300/tls.crt";
    let vars = [
        ("DB_HOST", "engine.example.invalid"),
        ("DB_PORT", "13306"),
        ("DB_NAME", "project_fixture"),
        ("DB_USER", "project_fixture_user"),
        ("DB_MAX_CONNECTIONS", "4"),
        ("REPLICAS", "3"),
        ("DB_ENGINE_MAX_CONNECTIONS", "200"),
        ("DB_ENGINE_OPERATOR_RESERVE", "5"),
        ("DB_ACQUIRE_TIMEOUT_SECONDS", "25"),
        ("DB_IDLE_TIMEOUT_SECONDS", "600"),
        ("DB_MAX_LIFETIME_SECONDS", "1800"),
        ("DB_SSL_MODE", "verify-identity"),
        ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
        ("RETENTION_CLAIM_DAYS", "30"),
        ("LISTEN_TLS_ENABLED", "1"),
        ("LISTEN_TLS_CLIENT_AUTH", "off"),
        ("LISTEN_TLS_CERT_FILE", missing),
        ("LISTEN_TLS_KEY_FILE", "/nonexistent-300/tls.key"),
        ("LISTEN_MAX_CONCURRENT_STREAMS", "256"),
        ("LISTEN_KEEPALIVE_INTERVAL_SECS", "30"),
        ("LISTEN_KEEPALIVE_TIMEOUT_SECS", "10"),
        ("LISTEN_MAX_HEADER_LIST_BYTES", "16384"),
        ("LISTEN_MAX_CONNECTION_AGE_SECS", "1800"),
    ];
    let stderr = refusal(&vars);
    assert!(stderr.contains(missing), "the path is not named: {stderr}");
    assert_eq!(
        stderr.matches("No such file or directory").count(),
        1,
        "the io reason must print exactly once: {stderr}"
    );
}

/// yaadgaar #300 item 2 (ledger 590, 733): the rotation schedule's refusal keeps its
/// cause out of `Display` (it is the `source`), so the binary must walk the
/// chain. A poll interval of `60s` is refused naming the knob AND the parse
/// reason, which prints exactly once.
#[test]
fn an_unparsable_rotation_interval_prints_its_parse_reason_once() {
    let dir = std::env::temp_dir().join(format!("project-db-300-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let password = dir.join("db-password");
    std::fs::write(&password, "not-a-real-password").unwrap();
    let password = password.to_str().unwrap().to_owned();
    let vars = [
        ("DB_HOST", "engine.example.invalid"),
        ("DB_PORT", "13306"),
        ("DB_NAME", "project_fixture"),
        ("DB_USER", "project_fixture_user"),
        ("DB_MAX_CONNECTIONS", "4"),
        ("REPLICAS", "3"),
        ("DB_ENGINE_MAX_CONNECTIONS", "200"),
        ("DB_ENGINE_OPERATOR_RESERVE", "5"),
        ("DB_ACQUIRE_TIMEOUT_SECONDS", "25"),
        ("DB_IDLE_TIMEOUT_SECONDS", "600"),
        ("DB_MAX_LIFETIME_SECONDS", "1800"),
        ("DB_SSL_MODE", "verify-identity"),
        ("DB_MIGRATION_LOCK_TIMEOUT_SECONDS", "60"),
        ("RETENTION_CLAIM_DAYS", "30"),
        ("LISTEN_TLS_ENABLED", "0"),
        ("LISTEN_TLS_CLIENT_AUTH", "off"),
        ("LISTEN_MAX_CONCURRENT_STREAMS", "256"),
        ("LISTEN_KEEPALIVE_INTERVAL_SECS", "30"),
        ("LISTEN_KEEPALIVE_TIMEOUT_SECS", "10"),
        ("LISTEN_MAX_HEADER_LIST_BYTES", "16384"),
        ("LISTEN_MAX_CONNECTION_AGE_SECS", "1800"),
        ("DB_PASSWORD_FILE", password.as_str()),
    ];
    let stderr = support::refusal_with_document(
        &vars,
        "tlsRotation:\n  pollSeconds: 60s\n  splayMaxSeconds: 300\n",
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        stderr.contains("pollSeconds"),
        "the knob is not named: {stderr}"
    );
    assert_eq!(
        stderr.matches("invalid digit found in string").count(),
        1,
        "the parse reason must print exactly once: {stderr}"
    );
}
