// The Cookbook scoring core: the model catalog, the per-model helpers that fit
// scoring reads, fit scoring itself, and the Windows hardware the scoring is
// measured against. Ported from `backend/services/cookbook/hwfit`.

pub mod fit;
pub mod hardware;
pub mod models;

// The boxed future every async surface of the Cookbook returns. The alias
// already exists for the attendance worker and must not be defined twice.
pub use crate::attendance::worker::BoxFut;
