// Shared MongoDB layer (`core::db`): database-name parsing, secret
// hygiene, the replay database guard, the pure index-decision logic,
// and the index-ensuring path through a fake lister and creator. No
// test here talks to a server: `Db::connect` is lazy (it parses
// options and builds the client), so a loopback URI with a synthetic
// password is enough to construct a `Db`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bson::doc;
use nexus_desktop::core::{
    Db, DbError, DesiredIndex, ExistingIndex, IndexError, IndexReport, database_name,
    decide_indexes, desired_indexes, ensure_indexes_with, mismatch_warning, wait_for_ping,
};
use nexus_desktop::gateway::config::Secret;

const SYNTHETIC_URI: &str = "mongodb://user:TOPSECRET@127.0.0.1:27017/nexus_rust_record";

#[test]
fn database_name_uses_uri_path() {
    assert_eq!(
        database_name("mongodb+srv://u:p@h/nexus_rust_record?x=1"),
        "nexus_rust_record"
    );
    assert_eq!(database_name("mongodb://h1:27017,h2:27017/mydb"), "mydb");
}

#[test]
fn database_name_is_taken_before_the_query() {
    assert_eq!(database_name("mongodb://h?authSource=a/b"), "test");
    assert_eq!(database_name("mongodb://h/db?x=a/b"), "db");
    assert_eq!(
        database_name("mongodb+srv://u:p%2Fq@h/nexus_rust_record"),
        "nexus_rust_record"
    );
}

#[test]
fn database_name_defaults_to_test_without_a_path() {
    assert_eq!(database_name("mongodb+srv://u:p@h"), "test");
    assert_eq!(database_name("mongodb+srv://u:p@h?x=1"), "test");
    assert_eq!(database_name("mongodb+srv://u:p@h/?x=1"), "test");
    assert_eq!(database_name("mongodb://127.0.0.1:27017/"), "test");
}

#[test]
fn db_error_never_contains_the_uri() {
    for error in [DbError::Unavailable, DbError::InvalidConfiguration] {
        let shown = format!("{error}");
        let debugged = format!("{error:?}");
        for text in [shown.as_str(), debugged.as_str()] {
            assert!(
                !text.contains(SYNTHETIC_URI),
                "error leaked the URI: {text}"
            );
            assert!(
                !text.contains("TOPSECRET"),
                "error leaked the password: {text}"
            );
        }
    }
    assert_eq!(format!("{}", DbError::Unavailable), "database unavailable");
}

#[tokio::test]
async fn debug_of_db_never_contains_the_uri() {
    let db = Db::connect(&Secret::new(SYNTHETIC_URI), false)
        .await
        .expect("lazy connect parses options without a server");
    assert_eq!(db.database_name(), "nexus_rust_record");
    let debugged = format!("{db:?}");
    assert!(
        !debugged.contains(SYNTHETIC_URI),
        "Debug leaked the URI: {debugged}"
    );
    assert!(
        !debugged.contains("TOPSECRET"),
        "Debug leaked the password: {debugged}"
    );
    assert!(
        !debugged.contains("user:"),
        "Debug leaked credentials: {debugged}"
    );
}

#[tokio::test]
async fn replay_refuses_any_other_database_before_network_io() {
    // A host that cannot resolve: if the guard ran after DNS or a
    // connection attempt this would stall or fail as Unavailable.
    let uri = Secret::new("mongodb+srv://u:TOPSECRET@nonexistent.invalid/test?x=1");
    let started = Instant::now();
    let error = Db::connect(&uri, true)
        .await
        .expect_err("replay against a non-test database must be refused");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "replay refusal took {:?}; it must precede network I/O",
        started.elapsed()
    );
    assert_eq!(error, DbError::InvalidConfiguration);
    let shown = format!("{error}:{error:?}");
    assert!(
        !shown.contains("TOPSECRET"),
        "error leaked the password: {shown}"
    );
    assert!(
        !shown.contains("nonexistent.invalid"),
        "error leaked the URI: {shown}"
    );
}

#[tokio::test]
async fn replay_accepts_the_test_database_name() {
    let db = Db::connect(&Secret::new(SYNTHETIC_URI), true)
        .await
        .expect("nexus_rust_record is the replay database");
    assert_eq!(db.database_name(), "nexus_rust_record");
}

#[tokio::test]
async fn ping_wait_returns_once_a_ping_succeeds() {
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    let result = wait_for_ping(
        || async {
            let n = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < 2 {
                Err(DbError::Unavailable)
            } else {
                Ok(())
            }
        },
        Duration::from_millis(5),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(result, Ok(()));
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn ping_wait_gives_up_as_unavailable_after_the_bound() {
    let started = Instant::now();
    let result = wait_for_ping(
        || async { Err(DbError::Unavailable) },
        Duration::from_millis(5),
        Duration::from_millis(100),
    )
    .await;
    assert_eq!(result, Err(DbError::Unavailable));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wait overran its bound: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn bounded_connect_refuses_configuration_at_once() {
    let uri = Secret::new("mongodb+srv://u:TOPSECRET@nonexistent.invalid/test?x=1");
    let started = Instant::now();
    let error = Db::connect_with_retry_for(&uri, true, Duration::from_secs(60))
        .await
        .expect_err("replay against a non-test database must be refused");
    assert_eq!(error, DbError::InvalidConfiguration);
    assert!(started.elapsed() < Duration::from_secs(1));
    let empty = Db::connect_with_retry_for(&Secret::new(""), false, Duration::from_secs(60))
        .await
        .expect_err("an empty URI is refused");
    assert_eq!(empty, DbError::InvalidConfiguration);
}

#[tokio::test]
async fn bounded_connect_gives_up_when_no_server_answers() {
    // Nothing listens on port 1; every ping fails fast with a refused
    // connection or the 3 s selection timeout, then the bound ends it.
    let uri = Secret::new("mongodb://u:p@127.0.0.1:1/nexus_rust_record");
    let error = Db::connect_with_retry_for(&uri, false, Duration::from_millis(500))
        .await
        .expect_err("no server answers");
    assert_eq!(error, DbError::Unavailable);
}

#[test]
fn desired_indexes_match_mongoose() {
    let summary = |collection: &str| {
        desired_indexes(collection)
            .iter()
            .map(|index| (index.name, index.key_field, index.unique))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        summary("users"),
        vec![("firebaseUID_1", "firebaseUID", true)]
    );
    assert_eq!(
        summary("conversations"),
        vec![("userId_1", "userId", false)]
    );
    assert_eq!(
        summary("messages"),
        vec![("conversationId_1", "conversationId", false)]
    );
    assert_eq!(
        summary("buildsessions"),
        vec![("userId_1", "userId", false)]
    );
    assert!(desired_indexes("nope").is_empty());
}

#[test]
fn index_decision_creates_only_the_missing_index() {
    let decision = decide_indexes("users", &[]);
    assert_eq!(decision.to_create.len(), 1);
    assert_eq!(decision.to_create[0].name, "firebaseUID_1");
    assert!(decision.to_create[0].unique);
    assert!(decision.mismatched.is_empty());

    // Only the default _id index exists: still missing.
    let decision = decide_indexes(
        "conversations",
        &[ExistingIndex {
            name: "_id_".to_string(),
            key: doc! { "_id": 1 },
            unique: false,
        }],
    );
    assert_eq!(decision.to_create.len(), 1);
    assert_eq!(decision.to_create[0].name, "userId_1");
    assert!(!decision.to_create[0].unique);
}

#[test]
fn index_decision_leaves_a_correct_index_alone() {
    let decision = decide_indexes(
        "users",
        &[ExistingIndex {
            name: "firebaseUID_1".to_string(),
            key: doc! { "firebaseUID": 1 },
            unique: true,
        }],
    );
    assert!(decision.to_create.is_empty());
    assert!(decision.mismatched.is_empty());
    assert_eq!(decision.existing_ok, vec!["firebaseUID_1".to_string()]);
}

#[test]
fn index_decision_reports_a_same_key_different_options_index_by_name() {
    // Same key, but not unique: leave it alone, never rebuild it, and
    // report the existing index by name.
    let decision = decide_indexes(
        "users",
        &[ExistingIndex {
            name: "firebaseUID_1".to_string(),
            key: doc! { "firebaseUID": 1 },
            unique: false,
        }],
    );
    assert!(
        decision.to_create.is_empty(),
        "a same-key index must not be recreated"
    );
    assert_eq!(decision.mismatched, vec!["firebaseUID_1".to_string()]);
    assert!(decision.existing_ok.is_empty());
}

#[test]
fn mismatch_warning_names_the_collection_and_index_only() {
    let index = ExistingIndex {
        name: "firebaseUID_1".to_string(),
        key: doc! { "firebaseUID": 1 },
        unique: false,
    };
    assert_eq!(
        mismatch_warning("users", &index),
        "index users.firebaseUID_1 has the desired key with different options; left alone"
    );
}

fn correct_indexes(collection: &str) -> Vec<ExistingIndex> {
    desired_indexes(collection)
        .into_iter()
        .map(|index| ExistingIndex {
            name: index.name.to_string(),
            key: index.key_document(),
            unique: index.unique,
        })
        .collect()
}

fn users_missing(collection: &'static str) -> Vec<ExistingIndex> {
    if collection == "users" {
        Vec::new()
    } else {
        correct_indexes(collection)
    }
}

fn users_different_options(collection: &'static str) -> Vec<ExistingIndex> {
    if collection == "users" {
        vec![ExistingIndex {
            name: "firebaseUID_1".to_string(),
            key: doc! { "firebaseUID": 1 },
            unique: false,
        }]
    } else {
        correct_indexes(collection)
    }
}

fn none_exist(_collection: &'static str) -> Vec<ExistingIndex> {
    Vec::new()
}

type Created = Rc<RefCell<Vec<(&'static str, DesiredIndex)>>>;
type Warnings = Rc<RefCell<Vec<String>>>;

/// Runs `ensure_indexes_with` against a fake server. `fail_on` makes
/// the create for that collection fail. Returns the result, every
/// create attempted, and every warning emitted.
async fn run_ensure(
    existing: fn(&'static str) -> Vec<ExistingIndex>,
    fail_on: Option<&'static str>,
) -> (Result<IndexReport, IndexError>, Created, Warnings) {
    let created: Created = Rc::default();
    let warnings: Warnings = Rc::default();
    let created_seen = Rc::clone(&created);
    let warnings_seen = Rc::clone(&warnings);
    let result = ensure_indexes_with(
        move |collection| {
            let indexes = existing(collection);
            async move { Ok::<Vec<ExistingIndex>, DbError>(indexes) }
        },
        move |collection, desired: DesiredIndex| {
            let name = desired.name.to_string();
            let fails = fail_on == Some(collection);
            created_seen.borrow_mut().push((collection, desired));
            async move {
                if fails {
                    Err(DbError::Unavailable)
                } else {
                    Ok(name)
                }
            }
        },
        move |message: &str| warnings_seen.borrow_mut().push(message.to_string()),
    )
    .await;
    (result, created, warnings)
}

#[tokio::test]
async fn ensure_indexes_creates_nothing_when_all_four_exist() {
    let (result, created, warnings) = run_ensure(correct_indexes, None).await;
    let report = result.expect("all four indexes present");
    assert!(created.borrow().is_empty(), "no create may run");
    assert!(warnings.borrow().is_empty());
    assert!(report.created.is_empty());
    assert_eq!(report.existing_ok.len(), 4);
}

#[tokio::test]
async fn ensure_indexes_creates_only_the_missing_index_with_mongoose_options() {
    let (result, created, _) = run_ensure(users_missing, None).await;
    let report = result.expect("one index missing");
    let created = created.borrow();
    assert_eq!(created.len(), 1, "only the missing index may be created");
    assert_eq!(created[0].0, "users");
    assert_eq!(created[0].1.name, "firebaseUID_1");
    assert_eq!(created[0].1.key_field, "firebaseUID");
    assert!(created[0].1.unique);
    assert_eq!(report.created, vec!["users.firebaseUID_1".to_string()]);
}

#[tokio::test]
async fn ensure_indexes_leaves_a_same_key_mismatch_alone_and_warns_once() {
    let (result, created, warnings) = run_ensure(users_different_options, None).await;
    let report = result.expect("a mismatch is reported, not an error");
    assert!(
        created
            .borrow()
            .iter()
            .all(|(collection, _)| *collection != "users"),
        "a same-key index must not be recreated"
    );
    assert_eq!(report.mismatched, vec!["users.firebaseUID_1".to_string()]);
    let warnings = warnings.borrow();
    assert_eq!(warnings.len(), 1, "one warning per mismatched index");
    assert_eq!(
        warnings[0],
        mismatch_warning(
            "users",
            &ExistingIndex {
                name: "firebaseUID_1".to_string(),
                key: doc! { "firebaseUID": 1 },
                unique: false,
            }
        )
    );
    assert!(
        !warnings[0].contains("mongodb"),
        "warning must not carry the URI"
    );
}

#[tokio::test]
async fn ensure_indexes_keeps_progress_when_a_later_create_fails() {
    let (result, created, _) = run_ensure(none_exist, Some("conversations")).await;
    let error = result.expect_err("the second create fails");
    assert_eq!(error.created, vec!["users.firebaseUID_1".to_string()]);
    assert_eq!(error.failed, "conversations.userId_1");
    assert_eq!(error.kind, DbError::Unavailable);
    let calls: Vec<&str> = created
        .borrow()
        .iter()
        .map(|(collection, _)| *collection)
        .collect();
    assert_eq!(
        calls,
        vec!["users", "conversations"],
        "creates after the first failure must not be attempted"
    );
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains("mongodb"), "error leaked the URI: {shown}");
}

// The replay guard must never be laxer than the driver: whenever the
// guard accepts `nexus_rust_record`, the driver's own parse must name
// the same database. The guard being stricter (refusing URIs the
// driver accepts, or accepting only URIs the driver then rejects) is
// safe; the reverse would let `--replay` write one database while the
// URI names another. Only non-SRV URIs are tabled here: SRV parsing
// performs DNS lookups, so it cannot run offline.
#[tokio::test]
async fn database_name_is_never_laxer_than_the_driver() {
    use mongodb::options::ClientOptions;

    use nexus_desktop::core::db::REPLAY_DATABASE;

    // (uri, the database_name the guard must derive)
    let table: [(&str, &str); 13] = [
        // Unencoded `/` in the password: the first slash is inside the
        // userinfo, so the guard's name swallows host and database.
        (
            "mongodb://user:p/ssw0rd@127.0.0.1:27017/nexus_rust_record",
            "ssw0rd@127.0.0.1:27017/nexus_rust_record",
        ),
        // Unencoded `?` in the password: everything from `?` is query
        // to the guard, leaving no path at all.
        (
            "mongodb://user:p?ssw0rd@127.0.0.1:27017/nexus_rust_record",
            "test",
        ),
        // Unencoded `@` in the password: ambiguous userinfo/host split.
        (
            "mongodb://user:p@ssw0rd@127.0.0.1:27017/nexus_rust_record",
            "nexus_rust_record",
        ),
        // `?authSource=a/b`: a slash inside the query is not a path.
        ("mongodb://127.0.0.1:27017?authSource=a/b", "test"),
        (
            "mongodb://127.0.0.1:27017/nexus_rust_record?authSource=a/b",
            "nexus_rust_record",
        ),
        // No path, and trailing slash: Mongoose's default `test`.
        ("mongodb://127.0.0.1:27017", "test"),
        ("mongodb://127.0.0.1:27017/", "test"),
        // Ordinary record database with a query.
        (
            "mongodb://127.0.0.1:27017/nexus_rust_record?x=1",
            "nexus_rust_record",
        ),
        // Userinfo only, no path.
        ("mongodb://user:pass@127.0.0.1:27017", "test"),
        // IPv6 loopback host.
        (
            "mongodb://[::1]:27017/nexus_rust_record",
            "nexus_rust_record",
        ),
        // Multi-host authority.
        (
            "mongodb://h1:27017,h2:27017/nexus_rust_record",
            "nexus_rust_record",
        ),
        // A different database altogether.
        ("mongodb://127.0.0.1:27017/otherdb", "otherdb"),
        // Percent-encoded slash in the database name is not the
        // record database to the guard.
        (
            "mongodb://127.0.0.1:27017/nexus%2Frust_record",
            "nexus%2Frust_record",
        ),
    ];

    for (uri, expected_guard) in table {
        let guard = database_name(uri);
        assert_eq!(guard, expected_guard, "guard name for {uri}");
        match ClientOptions::parse(uri).await {
            Ok(options) => {
                let driver = options.default_database.as_deref();
                assert!(
                    guard != REPLAY_DATABASE || driver == Some(REPLAY_DATABASE),
                    "guard admits {REPLAY_DATABASE} for {uri} but the driver parses {driver:?}: \
                     the guard must be the stricter one"
                );
            }
            Err(_) => {
                // The driver refuses the URI outright: `Db::connect`
                // fails the same way, so no wrong database is reached
                // even when the guard's name looks benign.
            }
        }
    }
}
