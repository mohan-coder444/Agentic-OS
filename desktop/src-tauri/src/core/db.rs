// The one MongoDB client shared by the auth and chat services in the
// Rust core (Stage 3, Decision 5): the official `mongodb` crate with a
// small pool, the database taken from the URI path (`test` when the
// path is empty, Mongoose's default), and the four Mongoose indexes
// verified at start — created only when missing, never rebuilt
// (Decision 12).
//
// The URI is a secret: it is never stored on `Db`, never printed, and
// driver errors are collapsed to `DbError::Unavailable` without their
// source, so neither `Display` nor `Debug` can leak credentials.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use bson::{Bson, Document, doc};
use futures_util::TryStreamExt;
use mongodb::options::ClientOptions;
use mongodb::options::IndexOptions;
use mongodb::{Client, Collection, Database, IndexModel};

use crate::gateway::config::Secret;

/// The replay database. In replay mode any other database is refused
/// before any network I/O (`record-env.mjs` asserts the same name).
pub const REPLAY_DATABASE: &str = "nexus_rust_record";

/// Collections whose Mongoose indexes this layer verifies.
const INDEXED_COLLECTIONS: [&str; 4] = ["users", "conversations", "messages", "buildsessions"];

/// The database named by a MongoDB URI: the path segment after the
/// authority, or `"test"` (Mongoose's default) when there is none.
pub fn database_name(uri: &str) -> String {
    let without_query = uri.split_once('?').map_or(uri, |(before, _)| before);
    let after_scheme = without_query
        .split_once("://")
        .map_or(without_query, |(_, rest)| rest);
    let name = after_scheme.split_once('/').map_or("", |(_, path)| path);
    if name.is_empty() {
        "test".to_string()
    } else {
        name.to_string()
    }
}

/// A database failure. `Unavailable` is what request handlers map to
/// RC3's 503 (sign-in) / 500 (chat). `InvalidConfiguration` is a URI
/// this layer refuses outright (empty, or the wrong database in
/// replay mode) before any network I/O. Neither variant carries the
/// underlying driver error: its text can contain the URI.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DbError {
    Unavailable,
    InvalidConfiguration,
}

impl DbError {
    fn unavailable(_error: mongodb::error::Error) -> Self {
        Self::Unavailable
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "database unavailable",
            Self::InvalidConfiguration => "database configuration refused",
        })
    }
}

impl fmt::Debug for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "Unavailable",
            Self::InvalidConfiguration => "InvalidConfiguration",
        })
    }
}

impl std::error::Error for DbError {}

/// One index that already exists on a collection, as reported by
/// `listIndexes`. `unique` is false when the server reports no
/// `unique` option.
#[derive(Clone, Debug, PartialEq)]
pub struct ExistingIndex {
    pub name: String,
    pub key: Document,
    pub unique: bool,
}

/// An index Mongoose would have created for a collection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesiredIndex {
    pub collection: &'static str,
    pub name: &'static str,
    pub key_field: &'static str,
    pub unique: bool,
}

impl DesiredIndex {
    pub fn key_document(&self) -> Document {
        doc! { self.key_field: 1 }
    }

    fn model(&self) -> IndexModel {
        IndexModel::builder()
            .keys(self.key_document())
            .options(
                IndexOptions::builder()
                    .name(self.name.to_string())
                    .unique(self.unique)
                    .build(),
            )
            .build()
    }
}

/// The indexes Mongoose creates for `collection` (empty for others).
pub fn desired_indexes(collection: &str) -> Vec<DesiredIndex> {
    let one =
        |collection: &'static str, name: &'static str, key_field: &'static str, unique: bool| {
            vec![DesiredIndex {
                collection,
                name,
                key_field,
                unique,
            }]
        };
    match collection {
        "users" => one("users", "firebaseUID_1", "firebaseUID", true),
        "conversations" => one("conversations", "userId_1", "userId", false),
        "messages" => one("messages", "conversationId_1", "conversationId", false),
        "buildsessions" => one("buildsessions", "userId_1", "userId", false),
        _ => Vec::new(),
    }
}

/// What `ensure_indexes` should do for one collection, decided purely
/// from the indexes that already exist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexDecision {
    /// Desired indexes with no same-key index present.
    pub to_create: Vec<DesiredIndex>,
    /// Names of existing indexes with a desired key but different
    /// options. Left alone, reported by name (Decision 12).
    pub mismatched: Vec<String>,
    /// Names of existing indexes that already match a desired index.
    pub existing_ok: Vec<String>,
}

fn is_ascending_one(value: &Bson) -> bool {
    matches!(value, Bson::Int32(1) | Bson::Int64(1))
}

fn same_key(existing: &ExistingIndex, desired: &DesiredIndex) -> bool {
    existing.key.len() == 1
        && existing
            .key
            .get(desired.key_field)
            .is_some_and(is_ascending_one)
}

/// Decide, for one collection, which desired indexes are missing and
/// which existing ones disagree on options.
pub fn decide_indexes(collection: &str, existing: &[ExistingIndex]) -> IndexDecision {
    let mut decision = IndexDecision::default();
    for desired in desired_indexes(collection) {
        match existing.iter().find(|index| same_key(index, &desired)) {
            None => decision.to_create.push(desired),
            Some(found) if found.unique == desired.unique => {
                decision.existing_ok.push(found.name.clone());
            }
            Some(found) => decision.mismatched.push(found.name.clone()),
        }
    }
    decision
}

/// The outcome of `Db::ensure_indexes`, across all four collections.
/// Entries are `"<collection>.<index name>"`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexReport {
    pub created: Vec<String>,
    pub mismatched: Vec<String>,
    pub existing_ok: Vec<String>,
}

/// The shared MongoDB handle. Clone it freely: clones share one
/// client (and its pool).
#[derive(Clone)]
pub struct Db {
    client: Client,
    name: String,
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db")
            .field("database", &self.name)
            .finish_non_exhaustive()
    }
}

/// A failed `ensure_indexes`: the indexes created before the failure
/// are kept, and the failing index is named. Neither the driver error
/// nor the URI is carried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexError {
    pub created: Vec<String>,
    pub failed: String,
    pub kind: DbError,
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "index {} could not be created ({}); {} created before",
            self.failed,
            self.kind,
            self.created.len()
        )
    }
}

impl std::error::Error for IndexError {}

/// The warning logged for an existing index whose key matches a
/// desired index but whose options differ. Names the collection and
/// index only.
pub fn mismatch_warning(collection: &str, index: &ExistingIndex) -> String {
    format!(
        "index {collection}.{} has the desired key with different options; left alone",
        index.name
    )
}

/// The index-ensuring path with the server behind two seams: `list`
/// returns one collection's existing indexes, `create` creates one
/// desired index and returns its name, `warn` receives each warning.
/// `Db::ensure_indexes` passes the real driver; tests pass fakes.
/// Creation stops at the first failure, and the error carries the
/// names created so far.
pub async fn ensure_indexes_with<L, LF, C, CF, W>(
    mut list: L,
    mut create: C,
    warn: W,
) -> Result<IndexReport, IndexError>
where
    L: FnMut(&'static str) -> LF,
    LF: Future<Output = Result<Vec<ExistingIndex>, DbError>>,
    C: FnMut(&'static str, DesiredIndex) -> CF,
    CF: Future<Output = Result<String, DbError>>,
    W: Fn(&str),
{
    let mut report = IndexReport::default();
    for collection_name in INDEXED_COLLECTIONS {
        let existing = list(collection_name).await.map_err(|kind| IndexError {
            created: report.created.clone(),
            failed: format!("{collection_name} (listIndexes)"),
            kind,
        })?;
        let decision = decide_indexes(collection_name, &existing);
        for desired in &decision.to_create {
            match create(collection_name, desired.clone()).await {
                Ok(name) => report.created.push(format!("{collection_name}.{name}")),
                Err(kind) => {
                    return Err(IndexError {
                        created: report.created,
                        failed: format!("{collection_name}.{}", desired.name),
                        kind,
                    });
                }
            }
        }
        for index in &existing {
            if decision.mismatched.contains(&index.name) {
                warn(&mismatch_warning(collection_name, index));
            }
        }
        for name in &decision.mismatched {
            report.mismatched.push(format!("{collection_name}.{name}"));
        }
        for name in &decision.existing_ok {
            report.existing_ok.push(format!("{collection_name}.{name}"));
        }
    }
    Ok(report)
}

/// Runs `ping` until it succeeds, sleeping `interval` between
/// attempts, for at most `bound` in total (an attempt in flight when
/// the bound passes is dropped). Exhausting the bound is `Unavailable`.
pub async fn wait_for_ping<P, PF>(
    mut ping: P,
    interval: Duration,
    bound: Duration,
) -> Result<(), DbError>
where
    P: FnMut() -> PF,
    PF: Future<Output = Result<(), DbError>>,
{
    let attempts = async {
        loop {
            if ping().await.is_ok() {
                return;
            }
            tokio::time::sleep(interval).await;
        }
    };
    tokio::time::timeout(bound, attempts)
        .await
        .map_err(|_| DbError::Unavailable)
}

impl Db {
    /// Parses `uri` and builds the client. For `mongodb+srv` URIs the
    /// SRV/TXT lookups are part of parsing. No server selection happens
    /// here: the driver connects lazily, and `ping` /
    /// `connect_with_retry` are what wait for a server. In replay mode
    /// a database other than `nexus_rust_record` is refused before any
    /// DNS or connection work.
    pub async fn connect(uri: &Secret, replay: bool) -> Result<Db, DbError> {
        if uri.is_empty() {
            return Err(DbError::InvalidConfiguration);
        }
        let name = database_name(uri.as_str());
        if replay && name != REPLAY_DATABASE {
            return Err(DbError::InvalidConfiguration);
        }
        let mut options = ClientOptions::parse(uri.as_str())
            .await
            .map_err(DbError::unavailable)?;
        options.max_pool_size = Some(4);
        options.server_selection_timeout = Some(Duration::from_secs(3));
        let client = Client::with_options(options).map_err(DbError::unavailable)?;
        Ok(Self { client, name })
    }

    /// `connect`, then ping every 3 s until a server answers — the
    /// loop RC3's `connectDB.js` runs at startup, kept outside the
    /// request path. Configuration refusals return at once.
    pub async fn connect_with_retry(uri: &Secret, replay: bool) -> Result<Db, DbError> {
        let db = Self::connect(uri, replay).await?;
        loop {
            if db.ping().await.is_ok() {
                return Ok(db);
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// `connect`, then wait up to `bound` for a successful ping, trying
    /// every 3 s. A server that never answers yields `Unavailable`;
    /// configuration refusals return at once, before any waiting.
    pub async fn connect_with_retry_for(
        uri: &Secret,
        replay: bool,
        bound: Duration,
    ) -> Result<Db, DbError> {
        let db = Self::connect(uri, replay).await?;
        wait_for_ping(|| db.ping(), Duration::from_secs(3), bound).await?;
        Ok(db)
    }

    /// The first successful server selection: `ping` against the
    /// configured database.
    pub async fn ping(&self) -> Result<(), DbError> {
        self.database()
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(DbError::unavailable)?;
        Ok(())
    }

    pub fn database_name(&self) -> &str {
        &self.name
    }

    pub fn database(&self) -> Database {
        self.client.database(&self.name)
    }

    pub fn collection(&self, name: &str) -> Collection<Document> {
        self.database().collection(name)
    }

    pub fn users(&self) -> Collection<Document> {
        self.collection("users")
    }

    pub fn conversations(&self) -> Collection<Document> {
        self.collection("conversations")
    }

    pub fn messages(&self) -> Collection<Document> {
        self.collection("messages")
    }

    pub fn builds(&self) -> Collection<Document> {
        self.collection("buildsessions")
    }

    /// Verify the four Mongoose indexes: list each collection's
    /// indexes (one read per collection), create only the missing
    /// ones with Mongoose's names and options, and leave any same-key
    /// index with different options untouched, reporting it by name.
    /// A collection that does not exist yet (`NamespaceNotFound` on
    /// `listIndexes`) simply has no indexes: they are created, which
    /// creates the collection.
    pub async fn ensure_indexes(&self) -> Result<IndexReport, IndexError> {
        ensure_indexes_with(
            |collection| {
                let collection = self.collection(collection);
                async move { existing_indexes(&collection).await }
            },
            |collection, desired: DesiredIndex| {
                let collection = self.collection(collection);
                async move {
                    collection
                        .create_index(desired.model())
                        .await
                        .map(|created| created.index_name)
                        .map_err(DbError::unavailable)
                }
            },
            |message| eprintln!("nexus-core: {message}"),
        )
        .await
    }
}

fn is_namespace_not_found(error: &mongodb::error::Error) -> bool {
    matches!(&*error.kind, mongodb::error::ErrorKind::Command(cmd) if cmd.code == 26)
}

/// The indexes currently on one collection. `NamespaceNotFound`
/// (code 26, a fresh database) reads as "no indexes yet".
async fn existing_indexes(
    collection: &Collection<Document>,
) -> Result<Vec<ExistingIndex>, DbError> {
    let mut cursor = match collection.list_indexes().await {
        Ok(cursor) => cursor,
        Err(error) if is_namespace_not_found(&error) => return Ok(Vec::new()),
        Err(error) => return Err(DbError::unavailable(error)),
    };
    let mut existing = Vec::new();
    loop {
        match cursor.try_next().await {
            Ok(Some(model)) => {
                let options = model.options;
                let name = options
                    .as_ref()
                    .and_then(|options| options.name.clone())
                    .unwrap_or_else(|| {
                        model
                            .keys
                            .iter()
                            .map(|(field, value)| format!("{field}_{value}"))
                            .collect::<Vec<_>>()
                            .join("_")
                    });
                existing.push(ExistingIndex {
                    name,
                    key: model.keys,
                    unique: options.and_then(|options| options.unique).unwrap_or(false),
                });
            }
            Ok(None) => return Ok(existing),
            Err(error) if is_namespace_not_found(&error) => return Ok(Vec::new()),
            Err(error) => return Err(DbError::unavailable(error)),
        }
    }
}
