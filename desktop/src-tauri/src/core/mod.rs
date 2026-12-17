// The Rust core's shared services: auth and chat in-process (Stage 3),
// behind the Stage 2 gateway. `db` is the one MongoDB client both use.

pub mod db;

pub use db::{
    Db, DbError, ExistingIndex, IndexDecision, IndexReport, database_name, decide_indexes,
    desired_indexes,
};
