use std::path::Path;
use std::time::Duration;

use super::*;
use yadgar_store::pool::MySqlSslMode;

/// An environment stating only what a test cares about.
fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    }
}

/// EVERY KNOB `pool_config` REQUIRES, WITH THE VALUE THE CHART WOULD RENDER.
///
/// There is no such thing as a partial environment for this function any
/// more, which is the whole of ADR-0569 restated as a fixture: a test that
/// used to pass `&[]` was asserting the defaults, and the defaults are gone.
///
/// THE VALUES ARE SENTINELS, not plausible ones. Nothing in this module, in
/// `store`, or in sqlx would arrive at `engine.example.invalid`, port 13306
/// or `verify-identity` on its own — so a field carrying one of these got it
/// from the lookup rather than from a fallback somebody left behind. The
/// former defaults (`127.0.0.1`, `3306`, `project`, `8`, `2`, `151`,
/// `required`) are deliberately absent from this list: a fixture repeating
/// them could not tell a read from a leftover default. The four pool-sizing
/// sentinels (`17`, `433`, `1291`, `9`) are likewise none of the shipped
/// chart values (`25`, `600`, `1800`, `5`) `yadgar-store` v0.4.0 stopped
/// defaulting (ADR-0837, ADR-0849), and `9` is deliberately not `3`
/// (`REPLICAS`'s own sentinel below) so a mutation swapping the two reads
/// would not go unnoticed.
const RENDERED: [(&str, &str); 12] = [
    ("DB_HOST", "engine.example.invalid"),
    ("DB_PORT", "13306"),
    ("DB_NAME", "okapi_3f19_fixture"),
    ("DB_USER", "okapi_3f19_user"),
    ("DB_MAX_CONNECTIONS", "4"),
    ("REPLICAS", "3"),
    ("DB_ENGINE_MAX_CONNECTIONS", "137"),
    ("DB_SSL_MODE", "verify-identity"),
    ("DB_ACQUIRE_TIMEOUT_SECONDS", "17"),
    ("DB_IDLE_TIMEOUT_SECONDS", "433"),
    ("DB_MAX_LIFETIME_SECONDS", "1291"),
    ("DB_ENGINE_OPERATOR_RESERVE", "9"),
];

/// The rendered environment, with `overrides` winning over it.
fn env_with<'a>(overrides: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |key| {
        overrides
            .iter()
            .chain(RENDERED.iter())
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    }
}

/// The rendered environment with ONE knob deleted — an unrendered variable.
fn env_without(omitted: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |key| {
        if key == omitted {
            return None;
        }
        RENDERED
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    }
}

/// `verify_identity` throughout, and never `required`.
///
/// `required` is what this module used to default to, so an implementation
/// that ignored the configuration entirely would pass a test fixed on it.
/// `verify_identity` is a mode neither this code nor sqlx would ever arrive
/// at on its own.
fn config_with(mode: MySqlSslMode) -> PoolConfig {
    PoolConfig {
        host: "engine.example.invalid".to_string(),
        port: 13306,
        database: "okapi_3f19_fixture".to_string(),
        username: "okapi_3f19_user".to_string(),
        max_connections: 4,
        replicas: 2,
        engine_max_connections: 151,
        // Not this test's concern (it is about `ssl_mode` alone), so these
        // are plain non-zero values rather than the `RENDERED` sentinels.
        operator_reserve: 5,
        acquire_timeout: Duration::from_secs(25),
        idle_timeout: Duration::from_secs(600),
        max_lifetime: Duration::from_secs(1800),
        ssl_mode: mode,
        ssl_ca: None,
    }
}

#[test]
fn the_probe_connects_with_the_configured_mode_not_a_mode_of_its_own() {
    let config = config_with(MySqlSslMode::VerifyIdentity);
    let options =
        probe_connect_options(&config, &Secret::new("fixture".to_string())).expect("options");

    // The defect this seam exists to prevent is a probe that describes its
    // own connection. Had it done so — hardcoding Required, or falling back
    // to sqlx's Preferred — this is the assertion that would not hold.
    assert!(
        matches!(options.get_ssl_mode(), MySqlSslMode::VerifyIdentity),
        "the probe did not take the configured ssl-mode"
    );

    // The rest of the connection comes from the same place, so a probe
    // pointed at a different host or database would be caught here too.
    // NO DSN in any message: an assert that interpolates one puts a username
    // into CI output.
    assert_eq!(options.get_host(), "engine.example.invalid");
    assert_eq!(options.get_port(), 13306);
    assert_eq!(options.get_username(), "okapi_3f19_user");
    assert_eq!(options.get_database(), Some("okapi_3f19_fixture"));
}

#[test]
fn certificate_verification_is_reachable_from_the_environment() {
    // The hyphen spelling is the one a chart writes; sqlx writes the
    // underscore.
    let config = pool_config(env_with(&[("DB_SSL_MODE", "verify-identity")])).expect("config");
    assert!(matches!(config.ssl_mode, MySqlSslMode::VerifyIdentity));
}

#[test]
fn verify_ca_is_refused_when_the_connection_options_are_built() {
    // `verify_ca` NAMES A CHECK NOTHING PERFORMS, which is why `store`
    // refuses it outright rather than documenting it. Measured in sqlx 0.9:
    // `sqlx-core`'s `net/tls/tls_rustls.rs` seeds the trust store with the
    // public web roots BEFORE appending the configured `ssl_ca`, so naming
    // an authority WIDENS trust and never restricts it; `sqlx-mysql`'s
    // `connection/tls.rs` then routes every mode but `VerifyIdentity`
    // through `NoHostnameTlsVerifier`, which maps a name mismatch to a
    // verified assertion.
    //
    // THE PROBE IS THE CALLER THIS PINS, and that is the point. The probe
    // opens its own connection before the pool exists, so a refusal that
    // lived only in `connect` would let the probe connect first — under the
    // very verifier being refused.
    let config = config_with(MySqlSslMode::VerifyCa);
    let err = probe_connect_options(&config, &Secret::new("fixture".to_string()))
        .expect_err("verify_ca must be refused before any connection is opened");

    assert!(
        matches!(err, BootError::Pool(PoolError::SslModeCannotVerify { .. })),
        "{err}"
    );

    // An operator reads this in a crash loop, so it has to name the mode
    // that WORKS. A refusal that only says no leaves them guessing between
    // three remaining values, two of which verify nothing either.
    let message = err.to_string();
    assert!(
        message.contains("verify_identity"),
        "the refusal must name the mode that does bind the engine's identity: {message}"
    );
}

/// A SENTINEL: nothing in this module or in `store` could produce this path,
/// so a test that sees it saw it travel from the environment.
const SENTINEL_CA: &str = "/etc/yadgar/okapi-3f19/engine-authority.pem";

#[test]
fn the_configured_certificate_authority_reaches_the_pool() {
    // A MODE IS NOT THE CAPABILITY. `verify_identity` checks a CHAIN, and
    // with no authority named sqlx falls back to the public web roots, which
    // sign no operator-issued engine certificate.
    let config = pool_config(env_with(&[("DB_SSL_CA_FILE", SENTINEL_CA)])).expect("config");

    assert_eq!(
        config.ssl_ca.as_deref(),
        Some(Path::new(SENTINEL_CA)),
        "the configured authority did not reach the pool configuration"
    );
}

#[test]
fn an_unset_or_empty_authority_is_no_authority_rather_than_an_empty_path() {
    // UNSET is the shipped deployment and must stay `None`: `Some` here
    // would name a file sqlx then fails to open, and a default CA path is a
    // policy this module has no business inventing.
    assert_eq!(pool_config(env_with(&[])).expect("config").ssl_ca, None);

    // EMPTY is the same statement written by a chart. Helm renders an unset
    // value as "", so a naive read turns "no authority" into `PathBuf::new()`
    // — a path sqlx opens and cannot, failing the boot of every deployment
    // that never asked for verification at all.
    for value in ["", " ", "\t", "\n"] {
        assert_eq!(
            pool_config(env_with(&[("DB_SSL_CA_FILE", value)]))
                .expect("config")
                .ssl_ca,
            None,
            "{value:?} must mean no authority, not an unopenable path"
        );
    }
}

#[test]
fn an_unrecognised_ssl_mode_refuses_the_boot_rather_than_falling_back() {
    // `yes` is not arbitrary: it is what a boolean-shaped answer looks like,
    // and failing open on a transport question is the class of bug rather
    // than one spelling of it.
    let err = pool_config(env_with(&[("DB_SSL_MODE", "yes")]))
        .expect_err("an unrecognised mode must refuse the boot");

    assert!(
        matches!(err, BootError::Pool(PoolError::UnknownSslMode { .. })),
        "{err}"
    );
}

/// THE PROPERTY THAT USED TO BE CALLED "the default encrypts", now that there
/// is no default to name.
///
/// What it guarded was never the value `required` — it was that an
/// unconfigured deployment could not silently arrive at `Preferred`, which
/// sqlx documents as falling back to an unencrypted connection. That
/// guarantee is STRUCTURAL now rather than a value: an environment naming no
/// mode does not reach `parse_ssl_mode` at all, it refuses the boot and names
/// DB_SSL_MODE. A default of `required` was the WEAKER form of the same
/// promise, because it also silently overrode an operator who meant to set a
/// mode and mistyped the variable's name.
#[test]
fn an_unset_ssl_mode_refuses_the_boot_rather_than_encrypting_by_default() {
    let err = pool_config(env_without(SSL_MODE_KEY))
        .expect_err("an unset ssl-mode must refuse the boot, not fall back to a value");

    let message = err.to_string();
    assert!(matches!(err, BootError::MissingKnob(_)), "{message}");
    assert!(message.contains(SSL_MODE_KEY), "{message}");

    // And the mode still travels when it IS named, so the refusal above is
    // not simply this function having stopped reading the variable.
    let config = pool_config(env_with(&[("DB_SSL_MODE", "required")])).expect("config");
    assert!(matches!(config.ssl_mode, MySqlSslMode::Required), "{err}");
}

/// THE ENGINE'S NAME AND USER TRAVEL FROM THE ENVIRONMENT, and no longer
/// from a constant in this file.
///
/// This test used to be `the_engine_defaults_name_this_module`, asserting
/// `project` out of an EMPTY environment — which is precisely the shape
/// ADR-0569 deletes. `chart/values.yaml` carries `database.name: project`
/// and `database.user: project` now, so a pod that connected to the wrong
/// database would be a chart edit rather than a copied constant. The
/// sentinels are what prove the read: nothing here could invent them.
#[test]
fn the_engines_name_and_user_travel_from_the_environment() {
    let config = pool_config(env_with(&[])).expect("config");
    assert_eq!(config.database, "okapi_3f19_fixture");
    assert_eq!(config.username, "okapi_3f19_user");
}

/// THE FOUR POOL-SIZING KNOBS TRAVEL FROM THE ENVIRONMENT, not from anything
/// compiled in. `yadgar-store` v0.4.0 deleted the last of these defaults
/// (ADR-0837, ADR-0849): `acquire_timeout`, `idle_timeout` and `max_lifetime`
/// used to be sqlx's own 30s/600s/1800s, and `operator_reserve` used to be
/// the `5` this module compiled in. This chart's `database.*` keys are now
/// the only source for all four, and the sentinels prove the read: nothing
/// in this module, `store`, or sqlx would arrive at seventeen seconds on its
/// own.
#[test]
fn the_pool_sizing_knobs_travel_from_the_environment() {
    let config = pool_config(env_with(&[])).expect("config");
    assert_eq!(config.acquire_timeout, Duration::from_secs(17));
    assert_eq!(config.idle_timeout, Duration::from_secs(433));
    assert_eq!(config.max_lifetime, Duration::from_secs(1291));
    assert_eq!(config.operator_reserve, 9);
}

/// EVERY KNOB IS PROVED REQUIRED, ONE AT A TIME.
///
/// A single test on one variable would pass while seven others kept a
/// fallback nobody could see, so the loop is the assertion. The refusal has
/// to NAME the knob: three of these are numbers, and an empty or absent
/// number that reached `.parse()` would produce a `ParseIntError` saying
/// "cannot parse integer from empty string" and naming nothing at all — the
/// operator would learn only that some value was unreadable.
#[test]
fn every_rendered_knob_is_required_and_the_refusal_names_it() {
    for (key, _) in RENDERED {
        let err = pool_config(env_without(key)).err().unwrap_or_else(|| {
            panic!("{key} is absent from the environment and pool_config did not refuse")
        });

        let message = err.to_string();
        assert!(
            matches!(err, BootError::MissingKnob(_)),
            "{key} refused, but not as a missing knob: {message}"
        );
        assert!(
            message.contains(key),
            "the refusal must name the knob it wants; {key} produced: {message}"
        );
    }
}

/// **THE CASE THAT DISCRIMINATES.** Helm renders an unset value as `""`, so a
/// nulled chart value arrives as set-but-empty rather than as absent. An
/// implementation collapsing the two into one branch is a defect this estate
/// found three separate times in one week, so the two messages are asserted
/// to DIFFER rather than merely to exist.
#[test]
fn an_empty_knob_refuses_with_a_message_of_its_own() {
    for (key, _) in RENDERED {
        let empty = pool_config(env_with(&[(key, "")]))
            .expect_err("an empty knob must refuse the boot")
            .to_string();
        let absent = pool_config(env_without(key))
            .expect_err("an absent knob must refuse the boot")
            .to_string();

        assert!(empty.contains("set but EMPTY"), "{key}: {empty}");
        assert!(absent.contains("NOT SET"), "{key}: {absent}");
        assert_ne!(empty, absent, "{key}: empty and absent share one message");
    }
}

/// SENTINELS for the listener's configuration: nothing in this module could
/// produce either path, so a test that sees one saw it travel from the
/// lookup.
const SENTINEL_CERT: &str = "/etc/yadgar/okapi-3f19/serving.crt";
const SENTINEL_KEY: &str = "/etc/yadgar/okapi-3f19/serving.key";
const SENTINEL_CLIENT_CA: &str = "/etc/yadgar/okapi-3f19/client-ca.crt";

/// THE LISTENER IS `yadgar_lifecycle::serve_tls::ServerTls` NOW (B-U5,
/// ADR-0846), and the crate's own suite proves its matrix. What only THIS
/// repository can prove is its wiring: that [`listener_tls`] reads the
/// `LISTEN` prefix and names the `tls` chart block, so every refusal an
/// operator meets points at the chart key this chart actually renders.
///
/// The assertion messages are static strings on purpose: a refusal that
/// interpolates an error naming certificate files is what CodeQL's
/// cleartext-logging rule flags.
fn refusal(pairs: &[(&str, &str)]) -> String {
    match listener_tls(env_of(pairs)) {
        Err(err @ BootError::ListenerTls { .. }) => err.to_string(),
        Err(_) => panic!("the listener's refusal must be BootError::ListenerTls"),
        Ok(_) => panic!("this environment must refuse the boot"),
    }
}

/// **ADR-0845.** Nothing configured used to mean the cleartext listener. It
/// refuses, naming the variable and the chart key.
#[test]
fn an_absent_tls_enabled_refuses_naming_the_variable_and_the_chart_key() {
    let message = refusal(&[("LISTEN_TLS_CLIENT_AUTH", "off")]);
    assert!(
        message.contains("LISTEN_TLS_ENABLED"),
        "the refusal must name LISTEN_TLS_ENABLED"
    );
    assert!(
        message.contains("`tls.enabled`"),
        "the refusal must name the chart key tls.enabled"
    );
}

/// **ADR-0854 (X-ADR-1).** `LISTEN_TLS_CLIENT_AUTH` has no default either:
/// absent and empty both refuse, naming the variable AND the chart key, and
/// they do so whether TLS is on or off.
#[test]
fn an_absent_or_empty_client_auth_refuses_naming_the_variable_and_the_chart_key() {
    for enabled in ["0", "1"] {
        let base = [
            ("LISTEN_TLS_ENABLED", enabled),
            ("LISTEN_TLS_CERT_FILE", SENTINEL_CERT),
            ("LISTEN_TLS_KEY_FILE", SENTINEL_KEY),
        ];
        let empty = [base[0], base[1], base[2], ("LISTEN_TLS_CLIENT_AUTH", "")];
        for message in [refusal(&base), refusal(&empty)] {
            assert!(
                message.contains("LISTEN_TLS_CLIENT_AUTH"),
                "an absent or empty mode must name LISTEN_TLS_CLIENT_AUTH"
            );
            assert!(
                message.contains("`tls.clientAuth`"),
                "an absent or empty mode must name the chart key tls.clientAuth"
            );
        }
    }
}

/// Exactly `off`, `optional` or `required`. A case variant or a boolean
/// spelling is how a typo becomes a posture, so it refuses by name.
#[test]
fn an_unknown_client_auth_refuses_naming_the_variable_and_the_chart_key() {
    for value in ["Required", "on", "true", "false", "bogus"] {
        let message = refusal(&[
            ("LISTEN_TLS_ENABLED", "1"),
            ("LISTEN_TLS_CERT_FILE", SENTINEL_CERT),
            ("LISTEN_TLS_KEY_FILE", SENTINEL_KEY),
            ("LISTEN_TLS_CLIENT_AUTH", value),
        ]);
        assert!(
            message.contains("LISTEN_TLS_CLIENT_AUTH"),
            "an unknown mode must name LISTEN_TLS_CLIENT_AUTH"
        );
        assert!(
            message.contains("`tls.clientAuth`"),
            "an unknown mode must name the chart key tls.clientAuth"
        );
        assert!(message.contains(value), "an unknown mode must quote it");
    }
}

/// A verifying mode with no authority to verify against refuses, naming the
/// CA variable and the chart key that fills it.
#[test]
fn a_verifying_mode_without_a_client_ca_refuses_naming_the_chart_key() {
    for mode in ["optional", "required"] {
        let message = refusal(&[
            ("LISTEN_TLS_ENABLED", "1"),
            ("LISTEN_TLS_CERT_FILE", SENTINEL_CERT),
            ("LISTEN_TLS_KEY_FILE", SENTINEL_KEY),
            ("LISTEN_TLS_CLIENT_AUTH", mode),
        ]);
        assert!(
            message.contains("LISTEN_TLS_CLIENT_CA_FILE"),
            "a verifying mode with no CA must name LISTEN_TLS_CLIENT_CA_FILE"
        );
        assert!(
            message.contains("`tls.clientCaSecret`"),
            "a verifying mode with no CA must name tls.clientCaSecret"
        );
    }
}

/// A cleartext listener cannot verify a client certificate, so a verifying
/// mode beside `LISTEN_TLS_ENABLED=0` refuses rather than pretending.
#[test]
fn a_verifying_mode_on_a_cleartext_listener_refuses() {
    for mode in ["optional", "required"] {
        let message = refusal(&[
            ("LISTEN_TLS_ENABLED", "0"),
            ("LISTEN_TLS_CLIENT_AUTH", mode),
            ("LISTEN_TLS_CLIENT_CA_FILE", SENTINEL_CLIENT_CA),
        ]);
        assert!(
            message.contains("`tls.enabled`") && message.contains("`tls.clientAuth`"),
            "a verifying mode on a cleartext listener must name both chart keys"
        );
    }
}

/// An EXPLICIT `"0"` with `off` is the cleartext listener, and a certificate
/// left beside it is the reverted state rather than an error.
#[test]
fn an_explicit_zero_with_client_auth_off_serves_cleartext() {
    let vars = [
        ("LISTEN_TLS_ENABLED", "0"),
        ("LISTEN_TLS_CLIENT_AUTH", "off"),
        ("LISTEN_TLS_CERT_FILE", SENTINEL_CERT),
        ("LISTEN_TLS_KEY_FILE", SENTINEL_KEY),
    ];
    assert!(
        listener_tls(env_of(&vars))
            .expect("\"0\" with off is a valid listener")
            .is_none(),
        "\"0\" must mean cleartext"
    );
}

/// Every path reaches the settings, proved with names the module could not
/// have chosen for itself — and the mode with them.
#[test]
fn the_certificate_the_key_the_mode_and_the_client_ca_all_arrive() {
    let vars = [
        ("LISTEN_TLS_ENABLED", "1"),
        ("LISTEN_TLS_CERT_FILE", SENTINEL_CERT),
        ("LISTEN_TLS_KEY_FILE", SENTINEL_KEY),
        ("LISTEN_TLS_CLIENT_AUTH", "required"),
        ("LISTEN_TLS_CLIENT_CA_FILE", SENTINEL_CLIENT_CA),
    ];
    let tls = listener_tls(env_of(&vars))
        .expect("a complete environment is a valid listener")
        .expect("the flag is \"1\"");
    assert_eq!(tls.cert_file(), Path::new(SENTINEL_CERT));
    assert_eq!(tls.key_file(), Path::new(SENTINEL_KEY));
    assert_eq!(tls.client_auth(), ClientAuth::Required);
    assert_eq!(tls.client_ca_file(), Some(Path::new(SENTINEL_CLIENT_CA)));
}

/// The two directions cannot configure each other. `DB_SSL_MODE` decides how
/// this module reaches its ENGINE and says nothing about what it serves, and
/// a bare `TLS_ENABLED` belongs to neither — so it does not satisfy the
/// prefixed `LISTEN_TLS_ENABLED` this function actually reads.
#[test]
fn the_engines_transport_does_not_configure_the_listener() {
    let message = refusal(&[
        ("DB_SSL_MODE", "verify-identity"),
        ("TLS_ENABLED", "1"),
        ("TLS_CERT_FILE", SENTINEL_CERT),
        ("LISTEN_TLS_CLIENT_AUTH", "off"),
    ]);
    assert!(
        message.contains("LISTEN_TLS_ENABLED"),
        "a bare TLS_ENABLED must not satisfy LISTEN_TLS_ENABLED"
    );
}

/// The crate returns one `io::Error` for both handlers, so what must not be
/// lost is the paragraph: an operator meeting this in a crash loop has to
/// read that BOTH signals are involved, that SIGTERM is the one Kubernetes
/// sends, and that there is no configuration value to go and correct.
///
/// **The `Err` path itself is not reachable from a test.** Producing it means
/// exhausting the process's signal-handler resources, which would break every
/// other test in the binary. So this asserts what an operator READS, not that
/// the failure occurs.
#[test]
fn a_handler_that_cannot_be_installed_names_both_signals_and_the_response() {
    let rendered = BootError::SignalHandler {
        source: std::io::Error::other("too many signal handlers"),
    }
    .to_string();

    for expected in [
        "SIGTERM",
        "SIGINT",
        "too many signal handlers",
        "no value to correct",
    ] {
        assert!(
            rendered.contains(expected),
            "the refusal no longer carries {expected:?}: {rendered}"
        );
    }
}

/// EVERY MISSING-KNOB REFUSAL NAMES THE CHART KEY, not only the variable
/// (ledger 1257). Before this, every one of these ended in the generic "The
/// chart renders it." — true, but not where. An operator reading a crash
/// loop is owed the line in `values.yaml` to edit, the same way
/// `boot::lock::migration_lock`'s refusal already names
/// `database.migrationLockTimeoutSeconds`.
///
/// **BOTH ABSENT AND EMPTY, not absent alone.** `env_required_chart` appends
/// the chart key to WHICHEVER sentence `env_required` chose, so a mutation
/// that appended it only on the absent branch — dropping it on the
/// set-but-empty one, which Helm's own nulled-value shape actually produces
/// — compiled, and until this loop also ran against `env_with(&[(key, "")])`
/// nothing here would have turned red.
#[test]
fn every_missing_knob_refusal_names_the_chart_key() {
    let expected: &[(&str, &str)] = &[
        ("DB_HOST", "database.host"),
        ("DB_PORT", "database.port"),
        ("DB_NAME", "database.name"),
        ("DB_USER", "database.user"),
        ("DB_MAX_CONNECTIONS", "database.maxConnections"),
        ("REPLICAS", "replicaCount"),
        ("DB_ENGINE_MAX_CONNECTIONS", "database.engineMaxConnections"),
        (SSL_MODE_KEY, "database.sslMode"),
        (ACQUIRE_TIMEOUT_KEY, ACQUIRE_TIMEOUT_CHART_KEY),
        (IDLE_TIMEOUT_KEY, IDLE_TIMEOUT_CHART_KEY),
        (MAX_LIFETIME_KEY, MAX_LIFETIME_CHART_KEY),
        (OPERATOR_RESERVE_KEY, OPERATOR_RESERVE_CHART_KEY),
    ];
    for (key, chart_key) in expected {
        let absent = pool_config(env_without(key)).unwrap_err().to_string();
        assert!(
            absent.contains(chart_key),
            "{key} refused absent without naming {chart_key}: {absent}"
        );

        let empty = pool_config(env_with(&[(key, "")])).unwrap_err().to_string();
        assert!(
            empty.contains(chart_key),
            "{key} refused empty without naming {chart_key}: {empty}"
        );
    }
}

/// EVERY UNPARSEABLE NUMERIC KNOB NAMES ITSELF, ITS VALUE AND THE CHART KEY
/// (ledger 1257). A bare `?` on `.parse()` used to reach
/// [`BootError::Int`] — a `ParseIntError` saying "invalid digit found in
/// string" and nothing else, so an operator learned only that SOME number
/// was unreadable.
#[test]
fn an_unparseable_numeric_knob_names_itself_the_value_and_the_chart_key() {
    let expected: &[(&str, &str)] = &[
        ("DB_PORT", "database.port"),
        ("DB_MAX_CONNECTIONS", "database.maxConnections"),
        ("REPLICAS", "replicaCount"),
        ("DB_ENGINE_MAX_CONNECTIONS", "database.engineMaxConnections"),
        (ACQUIRE_TIMEOUT_KEY, ACQUIRE_TIMEOUT_CHART_KEY),
        (IDLE_TIMEOUT_KEY, IDLE_TIMEOUT_CHART_KEY),
        (MAX_LIFETIME_KEY, MAX_LIFETIME_CHART_KEY),
        (OPERATOR_RESERVE_KEY, OPERATOR_RESERVE_CHART_KEY),
    ];
    for (key, chart_key) in expected {
        let err = pool_config(env_with(&[(key, "not-a-number")]))
            .expect_err("a non-numeric value must refuse the boot");
        let message = err.to_string();
        assert!(
            matches!(err, BootError::Unparsable { key: k, .. } if k == *key),
            "{key}: {message}"
        );
        assert!(message.contains(key), "{key}: {message}");
        assert!(message.contains(chart_key), "{key}: {message}");
        assert!(message.contains("not-a-number"), "{key}: {message}");
    }
}

/// `LISTEN` AND `METRICS_LISTEN` NAME THEMSELVES ON A BAD ADDRESS (ledger
/// 1257, coordinator review on project-db#54). `main.rs` cannot be
/// unit-tested, so this is the one place a mutation that deletes
/// `boot::parse_listen_addr`'s `map_err` — reverting to a bare `?` that
/// hands back an unnamed `AddrParseError` — turns red.
#[test]
fn an_unparseable_listen_address_names_the_variable() {
    for key in ["LISTEN", "METRICS_LISTEN"] {
        let message = parse_listen_addr(key, "notanaddr").unwrap_err();
        assert!(message.contains(key), "{key}: {message}");
        assert!(
            message.contains("not a usable socket address"),
            "{key}: {message}"
        );
    }
}

#[test]
fn a_usable_listen_address_parses_to_the_socket_addr_it_names() {
    assert_eq!(
        parse_listen_addr("LISTEN", "127.0.0.1:50051").unwrap(),
        "127.0.0.1:50051".parse().unwrap()
    );
}

// ── ADR-1006: THE LISTENER'S SERVER LIMITS ───────────────────────────────────
//
// `yadgar_lifecycle::serve_tls::ServerLimits` has NO default (ADR-0569), so the
// five keys are required and this module's only job is to read them under the
// `LISTEN` prefix, name the `server.limits` chart block in every refusal, and
// route the refusal through `BootError`.

/// The five keys at the chart's shipped values (ADR-1006), as `server.limits`
/// in `chart/values.yaml` renders them.
///
/// `LISTEN_MAX_CONNECTION_AGE_SECS` is read by the library from v0.4.0 on
/// (yadgarhq/lifecycle#78); this repository pins v0.5.3, so it is in
/// `LIMIT_CHART_KEYS` with the other four.
const LIMITS: [(&str, &str); 5] = [
    ("LISTEN_MAX_CONCURRENT_STREAMS", "256"),
    ("LISTEN_KEEPALIVE_INTERVAL_SECS", "30"),
    ("LISTEN_KEEPALIVE_TIMEOUT_SECS", "10"),
    ("LISTEN_MAX_HEADER_LIST_BYTES", "16384"),
    ("LISTEN_MAX_CONNECTION_AGE_SECS", "1800"),
];

/// Each variable and the chart value that renders it, which a refusal must name.
const LIMIT_CHART_KEYS: [(&str, &str); 5] = [
    (
        "LISTEN_MAX_CONCURRENT_STREAMS",
        "server.limits.maxConcurrentStreams",
    ),
    (
        "LISTEN_KEEPALIVE_INTERVAL_SECS",
        "server.limits.keepaliveIntervalSeconds",
    ),
    (
        "LISTEN_KEEPALIVE_TIMEOUT_SECS",
        "server.limits.keepaliveTimeoutSeconds",
    ),
    (
        "LISTEN_MAX_HEADER_LIST_BYTES",
        "server.limits.maxHeaderListBytes",
    ),
    (
        "LISTEN_MAX_CONNECTION_AGE_SECS",
        "server.limits.maxConnectionAgeSeconds",
    ),
];

fn limits_refusal(pairs: &[(&str, &str)]) -> String {
    match listener_limits(env_of(pairs)) {
        Err(err @ BootError::ListenerLimits { .. }) => err.to_string(),
        Err(_) => panic!("the limits' refusal must be BootError::ListenerLimits"),
        Ok(limits) => panic!("expected a refusal, got {limits:?}"),
    }
}

/// THE READ IS REAL: every value comes from the lookup, none from a leftover
/// default. The values differ from the chart's, so a mutation that ignored the
/// lookup could not pass.
#[test]
fn the_limits_are_read_from_the_listen_prefix() {
    let limits = listener_limits(env_of(&[
        ("LISTEN_MAX_CONCURRENT_STREAMS", "17"),
        ("LISTEN_KEEPALIVE_INTERVAL_SECS", "41"),
        ("LISTEN_KEEPALIVE_TIMEOUT_SECS", "7"),
        ("LISTEN_MAX_HEADER_LIST_BYTES", "2048"),
        ("LISTEN_MAX_CONNECTION_AGE_SECS", "3600"),
    ]))
    .expect("a full, in-range set of limits");
    assert_eq!(limits.max_concurrent_streams(), 17);
    assert_eq!(limits.keepalive_interval(), Duration::from_secs(41));
    assert_eq!(limits.keepalive_timeout(), Duration::from_secs(7));
    assert_eq!(limits.max_header_list_bytes(), 2048);
}

#[test]
fn the_charts_shipped_limits_are_accepted() {
    listener_limits(env_of(&LIMITS)).expect("the chart's defaults must boot");
}

/// ABSENCE REFUSES, one key at a time, naming the variable AND the chart value.
#[test]
fn an_absent_limit_is_refused_naming_the_variable_and_the_chart_key() {
    for (var, chart_key) in LIMIT_CHART_KEYS {
        let present: Vec<(&str, &str)> =
            LIMITS.iter().copied().filter(|(k, _)| *k != var).collect();
        let message = limits_refusal(&present);
        assert!(message.contains(var), "{var}: {message}");
        assert!(message.contains(chart_key), "{var}: {message}");
    }
}

#[test]
fn a_limit_that_is_not_a_number_or_out_of_range_is_refused_naming_both() {
    for (var, chart_key) in LIMIT_CHART_KEYS {
        for bad in ["not-a-number", "0", "99999999999"] {
            let mut pairs: Vec<(&str, &str)> =
                LIMITS.iter().copied().filter(|(k, _)| *k != var).collect();
            pairs.push((var, bad));
            let message = limits_refusal(&pairs);
            assert!(message.contains(var), "{var}={bad}: {message}");
            assert!(message.contains(chart_key), "{var}={bad}: {message}");
        }
    }
}

/// The one cross-key rule: a keepalive PING must be judged lost before the next
/// is sent. The chart cannot express it in its schema, so a render check
/// refuses it there and the binary refuses it here.
#[test]
fn a_keepalive_timeout_not_below_the_interval_is_refused() {
    let message = limits_refusal(&[
        ("LISTEN_MAX_CONCURRENT_STREAMS", "256"),
        ("LISTEN_KEEPALIVE_INTERVAL_SECS", "10"),
        ("LISTEN_KEEPALIVE_TIMEOUT_SECS", "10"),
        ("LISTEN_MAX_HEADER_LIST_BYTES", "16384"),
        ("LISTEN_MAX_CONNECTION_AGE_SECS", "1800"),
    ]);
    assert!(
        message.contains("LISTEN_KEEPALIVE_TIMEOUT_SECS"),
        "{message}"
    );
    assert!(
        message.contains("server.limits.keepaliveTimeoutSeconds"),
        "{message}"
    );
}

/// `retention.claimDays` (stage B2, ADR-1841): unset, empty, not a number,
/// below 2 or above 3650 refuses the boot naming the variable and the chart
/// key; a value in range is returned as read.
#[test]
fn the_claim_window_refuses_every_bad_value_by_name() {
    for bad in [
        None,
        Some(""),
        Some("x"),
        Some("1"),
        Some("3651"),
        Some("-3"),
        Some("0"),
    ] {
        let pairs: Vec<(&str, &str)> = bad
            .map(|v| vec![("RETENTION_CLAIM_DAYS", v)])
            .unwrap_or_default();
        let err = claim_retention_days(env_of(&pairs))
            .expect_err("a bad window must refuse")
            .to_string();
        assert!(err.contains("RETENTION_CLAIM_DAYS"), "{bad:?}: {err}");
        assert!(err.contains("retention.claimDays"), "{bad:?}: {err}");
    }
    for (raw, days) in [("2", 2), ("30", 30), ("3650", 3650)] {
        let got = claim_retention_days(env_of(&[("RETENTION_CLAIM_DAYS", raw)])).expect(raw);
        assert_eq!(got, days);
    }
}
