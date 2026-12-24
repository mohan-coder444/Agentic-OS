// The Rust core's shared services: auth and chat in-process (Stage 3),
// behind the Stage 2 gateway. `db` is the one MongoDB client both use.

pub mod auth;
pub mod builds;
pub mod chat;
pub mod config;
pub mod conversations;
pub mod cookbook;
pub mod cookies;
pub mod db;
pub mod errors;
pub mod firebase;
pub mod http;
pub mod key;
pub mod lifecycle;
pub mod messages;
pub mod session_store;
pub mod sessions;
pub mod standalone;
pub mod validate;
pub mod vectors;

pub use lifecycle::{CoreHandle, CoreState, InitCancel, OwnershipSink, PortHolderChecker};

pub use db::{
    Db, DbError, DesiredIndex, ExistingIndex, IndexDecision, IndexError, IndexReport,
    database_name, decide_indexes, desired_indexes, ensure_indexes_with, mismatch_warning,
    wait_for_ping,
};
pub use standalone::{
    CookbookArgs, CookbookServe, CoreArgs, CoreCommand, CoreConfig, CoreConfigError, CoreServers,
    check_replay_database, cookbook_paths, cookbook_probe, init_tls_material, load_core_config,
    mongo_uri_from_env, parse_core_args, parse_core_command, resolve_project_id, serve_core,
    serve_core_with_cookbook,
};
