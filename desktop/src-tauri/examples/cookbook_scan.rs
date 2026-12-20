// Prints the readings the Cookbook scans for and the first five models the
// ranking picks on this machine. It runs the real Windows probe once
// (`fresh = true`), so the output can be checked against the OS readings on
// the host. No ports, no state, no network: Task 16 reuses this as the hardware
// check.

use std::sync::Arc;
use std::time::Instant;

use nexus_desktop::core::cookbook::fit::{RankOptions, System, rank_models};
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, HardwareCache, PROBE_TIMEOUT, WindowsProbe,
};
use serde_json::Value;

fn field<'a>(system: &'a System, key: &str) -> &'a Value {
    system.get(key).unwrap_or(&Value::Null)
}

#[tokio::main]
async fn main() {
    let clock: Arc<dyn Fn() -> Instant + Send + Sync> = Arc::new(Instant::now);
    let cache = HardwareCache::new(
        Arc::new(WindowsProbe::discover()),
        CACHE_TTL,
        PROBE_TIMEOUT,
        clock,
    );
    let system = cache.system(true).await;

    if system.get("error").is_some() {
        // Fixed text only: the underlying error can name the PowerShell
        // executable and its full path, which must not be printed.
        println!("error: hardware scan failed");
        return;
    }

    println!("total_ram_gb: {}", field(&system, "total_ram_gb"));
    println!("available_ram_gb: {}", field(&system, "available_ram_gb"));
    println!("cpu_cores: {}", field(&system, "cpu_cores"));
    println!("gpu_name: {}", field(&system, "gpu_name"));
    println!("has_gpu: {}", field(&system, "has_gpu"));

    let rows = rank_models(&system, &RankOptions::default());
    for (position, row) in rows.iter().take(5).enumerate() {
        let name = row.get("name").and_then(Value::as_str).unwrap_or("unknown");
        println!("rank {}: {name}", position + 1);
    }
}
