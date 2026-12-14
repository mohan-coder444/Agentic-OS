// Reviewed attendance templates.
//
// The three sources are never retyped in Rust: build.rs runs RC3's
// desktop/attendance/export-reviewed.mjs, which renders them from
// template.mjs, and panics unless each file's SHA-256 is exactly the pinned
// value below. The bytes embedded here are those exported files. On first
// use they are re-hashed and the process refuses to continue on any drift,
// mirroring template.mjs's module-load check. No candidate code is ever
// imported or evaluated by this module.

use std::sync::Once;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const BASE_REVISION_ID: &str = "base";
pub const BASE_SHA256: &str = "d2adfe2530993e02827655b528226ca2c21e0302eba920cb3fe4fc55797c375a";
pub const ABSENT_SHA256: &str = "03d1efa8f79934a54bd9877283754febb232ff0e8d0084bd376102fc518a608c";
pub const PRESENT_SHA256: &str = "dae86c1c53ff0baf93787246cbff47d5888c4790352b39e12d0d6494d305be03";

static BASE_SOURCE: &str = include_str!(concat!(env!("OUT_DIR"), "/attendance/base.mjs"));
static ABSENT_SOURCE: &str = include_str!(concat!(env!("OUT_DIR"), "/attendance/absent.mjs"));
static PRESENT_SOURCE: &str = include_str!(concat!(env!("OUT_DIR"), "/attendance/present.mjs"));

/// Lowercase hex SHA-256 of `value`'s UTF-8 bytes, as RC3 computes it.
pub fn sha256_hex(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Absent,
    Present,
}

/// One of the three reviewed revisions. `source` is always a reviewed
/// template; a caller-constructed revision only becomes loadable or
/// promotable after its bytes are checked against these exact sources and
/// their hashes (see the store).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub source: &'static str,
    pub revision_id: String,
}

impl Revision {
    pub fn id(&self) -> &str {
        &self.revision_id
    }
}

static CHECKED: Once = Once::new();

fn ensure_checked() {
    CHECKED.call_once(|| {
        assert_eq!(
            sha256_hex(BASE_SOURCE),
            BASE_SHA256,
            "reviewed attendance template changed"
        );
        assert_eq!(
            sha256_hex(ABSENT_SOURCE),
            ABSENT_SHA256,
            "reviewed attendance template changed"
        );
        assert_eq!(
            sha256_hex(PRESENT_SOURCE),
            PRESENT_SHA256,
            "reviewed attendance template changed"
        );
    });
}

/// The reviewed base (`None`) or the candidate adding one status filter.
/// Source bytes never come from the caller.
pub fn render(op: Option<Status>) -> Revision {
    ensure_checked();
    match op {
        None => Revision {
            source: BASE_SOURCE,
            revision_id: BASE_REVISION_ID.to_string(),
        },
        Some(Status::Absent) => Revision {
            source: ABSENT_SOURCE,
            revision_id: ABSENT_SHA256.to_string(),
        },
        Some(Status::Present) => Revision {
            source: PRESENT_SOURCE,
            revision_id: PRESENT_SHA256.to_string(),
        },
    }
}

/// The reviewed revision whose source is exactly `source`, if any. Task 5
/// uses this to accept only exact reviewed bytes.
pub fn trusted(source: &str) -> Option<Revision> {
    ensure_checked();
    if source == BASE_SOURCE {
        Some(render(None))
    } else if source == ABSENT_SOURCE {
        Some(render(Some(Status::Absent)))
    } else if source == PRESENT_SOURCE {
        Some(render(Some(Status::Present)))
    } else {
        None
    }
}
