// A stand-in for `docker` used by tests/verifier.rs: `run` sleeps far longer
// than any test timeout so cancellation/timeout paths must kill it, and
// `kill` (the verifier's own-container termination) succeeds at once. It
// never runs anything else and ignores all other arguments. Real Docker
// behaviour is only exercised by the #[ignore]d test in tests/verifier.rs.

use std::time::Duration;

fn main() {
    let first = std::env::args().nth(1).unwrap_or_default();
    if first == "kill" {
        return;
    }
    std::thread::sleep(Duration::from_secs(30));
}
