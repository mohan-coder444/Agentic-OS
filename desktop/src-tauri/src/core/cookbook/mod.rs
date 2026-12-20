// The Cookbook core: the model catalog, the per-model helpers that fit
// scoring reads, fit scoring itself, the Windows hardware the scoring is
// measured against, and the state the app keeps on disk (paths, the atomic
// JSON store and model identity). Ported from `backend/services/cookbook`.

pub mod fit;
pub mod hardware;
pub mod identity;
pub mod models;
pub mod paths;
pub mod state;

// The boxed future every async surface of the Cookbook returns. The alias
// already exists for the attendance worker and must not be defined twice.
pub use crate::attendance::worker::BoxFut;
