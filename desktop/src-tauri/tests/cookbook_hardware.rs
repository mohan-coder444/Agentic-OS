// The Windows hardware probe and the cache in front of it, ported from
// `backend/services/cookbook/hwfit/hardware.py` (`_detect_windows`,
// `detect_system`, `CACHE_TTL`).
//
// Nothing here spawns PowerShell except the manual `#[ignore]`d test: the
// parser is exercised against CIM JSON text shaped exactly like the
// `ConvertTo-Json -Compress` output at `hardware.py:470-540`, and the cache is
// driven by an injected probe and an injected clock. Every system dict must
// carry the `_detect_windows` keys in Python's insertion order, because the
// downstream rows and profiles are compared with key order intact.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_desktop::core::cookbook::fit::{RankOptions, System, rank_models};
use nexus_desktop::core::cookbook::hardware::{
    CACHE_TTL, HardwareCache, HardwareProbe, PROBE_TIMEOUT, fixed_probe_from_file,
    system_from_probe_output,
};
use serde_json::{Value, json};

// CPU only: no adapter rows at all. Modeled on a machine whose
// Win32_VideoController query returns nothing usable.
const CIM_CPU_ONLY: &str = concat!(
    r#"{"ram_gb":64.0,"avail_gb":51.2,"cpu_name":"AMD Ryzen 9 7950X 16-Core Processor","#,
    r#""cpu_cores":32.0,"arch":64,"adapters":[]}"#
);

// The Stage 3 host: Radeon 780M iGPU reported by WMI with the 4 GiB AdapterRAM
// cap. `cpu_cores` arrives as a float because Measure-Object's Sum is a double.
const CIM_INTEGRATED_AMD: &str = concat!(
    r#"{"ram_gb":15.6,"avail_gb":9.4,"#,
    r#""cpu_name":"AMD Ryzen 7 8845HS w/ Radeon 780M Graphics","cpu_cores":16.0,"arch":64,"#,
    r#""gpu_name":"AMD Radeon 780M","gpu_vram_gb":4.0,"gpu_count":1,"gpu_backend":"cpu_x86","#,
    r#""adapters":["4293918720|AMD Radeon 780M"]}"#
);

// A discrete NVIDIA card as WMI sees it: AdapterRAM is capped at 4 GiB, so the
// CIM number must never win over nvidia-smi.
const CIM_NVIDIA_CAPPED: &str = concat!(
    r#"{"ram_gb":32.0,"avail_gb":24.6,"#,
    r#""cpu_name":"AMD Ryzen 5 5600X 6-Core Processor","cpu_cores":12.0,"arch":64,"#,
    r#""gpu_name":"NVIDIA GeForce RTX 4060 Laptop GPU","gpu_vram_gb":4.0,"gpu_count":1,"#,
    r#""gpu_backend":"cpu_x86","adapters":["4293918720|NVIDIA GeForce RTX 4060 Laptop GPU"]}"#
);

// A laptop with a discrete NVIDIA card next to an integrated Intel adapter.
const CIM_NVIDIA_PLUS_INTEGRATED: &str = concat!(
    r#"{"ram_gb":32.0,"avail_gb":20.1,"#,
    r#""cpu_name":"Intel(R) Core(TM) Ultra 7 155H","cpu_cores":22.0,"arch":64,"#,
    r#""gpu_name":"Intel(R) Arc(TM) Graphics","gpu_vram_gb":2.0,"gpu_count":1,"#,
    r#""gpu_backend":"cpu_x86","adapters":["#,
    r#""2147483648|Intel(R) Arc(TM) Graphics","8589934592|NVIDIA GeForce RTX 4060 Laptop GPU"]}"#
);

const NVIDIA_8188: &str = "8188, NVIDIA GeForce RTX 4060 Laptop GPU\n";
const NVIDIA_2X24564: &str = "24564, NVIDIA GeForce RTX 4090\n24564, NVIDIA GeForce RTX 4090\n";
const NVIDIA_6141: &str = "6141, NVIDIA GeForce RTX 4050 Laptop GPU\n";

// Windows PowerShell 5.1 prints a whole-number Round as `64`, where pwsh prints
// `64.0`. The dict must still serialize as Python's oracle does.
const CIM_WHOLE_NUMBER_RAM: &str = concat!(
    r#"{"ram_gb":64,"avail_gb":8,"#,
    r#""cpu_name":"AMD Ryzen 9 7950X 16-Core Processor","cpu_cores":32.0,"arch":64,"adapters":[]}"#
);

// WMI sometimes reports AdapterRAM as 0/null for integrated adapters, so the
// adapter is named by its row alone.
const CIM_ADAPTER_WITHOUT_RAM: &str = concat!(
    r#"{"ram_gb":15.6,"avail_gb":9.4,"#,
    r#""cpu_name":"AMD Ryzen 7 8845HS w/ Radeon 780M Graphics","cpu_cores":16.0,"arch":64,"#,
    r#""adapters":["|AMD Radeon(TM) Graphics"]}"#
);

/// `_detect_windows` inserts these keys, in this order, for every Windows
/// result. `gpus` (NVIDIA only) and `gpu_only` are appended after them.
const WINDOWS_KEYS: &[&str] = &[
    "total_ram_gb",
    "available_ram_gb",
    "cpu_cores",
    "cpu_name",
    "has_gpu",
    "gpu_name",
    "gpu_vram_gb",
    "gpu_count",
    "backend",
    "homogeneous",
    "gpu_error",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn keys(system: &System) -> Vec<&str> {
    system.keys().map(String::as_str).collect()
}

fn detect(cim: &str, nvidia: Option<&str>) -> System {
    system_from_probe_output(cim, nvidia).unwrap_or_else(|error| panic!("probe {error}"))
}

/// The system the counting probes below return: the integrated AMD machine.
fn fixture_system() -> System {
    detect(CIM_INTEGRATED_AMD, None)
}

/// A probe that counts how often it is asked and (optionally) blocks.
struct CountingProbe {
    calls: Arc<AtomicUsize>,
    delay: Duration,
}

impl HardwareProbe for CountingProbe {
    fn probe(&self) -> Result<System, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        Ok(fixture_system())
    }
}

/// A probe that always fails, like a PowerShell that exits non-zero.
struct FailingProbe {
    calls: Arc<AtomicUsize>,
}

impl HardwareProbe for FailingProbe {
    fn probe(&self) -> Result<System, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err("powershell exited with status 1".to_string())
    }
}

/// A probe that fails after a delay, so a second caller is certain to be
/// waiting when the failure lands.
struct DelayedFailingProbe {
    calls: Arc<AtomicUsize>,
    delay: Duration,
}

impl HardwareProbe for DelayedFailingProbe {
    fn probe(&self) -> Result<System, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        Err("powershell exited with status 1".to_string())
    }
}

/// An injected clock: the returned handle moves time forward explicitly.
fn manual_clock() -> (Arc<dyn Fn() -> Instant + Send + Sync>, Arc<Mutex<Instant>>) {
    let now = Arc::new(Mutex::new(Instant::now()));
    let handle = Arc::clone(&now);
    let clock: Arc<dyn Fn() -> Instant + Send + Sync> =
        Arc::new(move || *handle.lock().expect("clock lock"));
    (clock, now)
}

fn advance(clock: &Arc<Mutex<Instant>>, by: Duration) {
    *clock.lock().expect("clock lock") += by;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn coalesces_concurrent_calls_into_one_probe() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = CountingProbe {
        calls: Arc::clone(&calls),
        delay: Duration::from_millis(200),
    };
    let cache = Arc::new(HardwareCache::new(
        Arc::new(probe),
        CACHE_TTL,
        PROBE_TIMEOUT,
        manual_clock().0,
    ));

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let cache = Arc::clone(&cache);
        tasks.push(tokio::spawn(async move { cache.system(false).await }));
    }
    let mut systems = Vec::new();
    for task in tasks {
        systems.push(task.await.expect("caller task"));
    }

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "one probe for eight callers"
    );
    for system in &systems {
        assert_eq!(system, &systems[0], "every caller sees the same snapshot");
    }
}

#[tokio::test]
async fn cache_holds_24_hours_and_fresh_bypasses() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = CountingProbe {
        calls: Arc::clone(&calls),
        delay: Duration::ZERO,
    };
    let (clock, now) = manual_clock();
    let cache = HardwareCache::new(Arc::new(probe), CACHE_TTL, PROBE_TIMEOUT, clock);

    let first = cache.system(false).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    advance(&now, Duration::from_secs(23 * 60 * 60));
    let cached = cache.system(false).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "23 h later still cached");
    assert_eq!(cached, first);

    advance(&now, Duration::from_secs(2 * 60 * 60));
    let expired = cache.system(false).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "25 h later the snapshot expires"
    );
    assert_eq!(expired, first);

    let fresh = cache.system(true).await;
    assert_eq!(calls.load(Ordering::SeqCst), 3, "fresh bypasses the cache");
    assert_eq!(fresh, first);

    let after_fresh = cache.system(false).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "a fresh probe is itself cached"
    );
    assert_eq!(after_fresh, first);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_timeout_returns_error_and_is_not_cached() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = CountingProbe {
        calls: Arc::clone(&calls),
        delay: Duration::from_millis(500),
    };
    let cache = HardwareCache::new(
        Arc::new(probe),
        CACHE_TTL,
        Duration::from_millis(50),
        manual_clock().0,
    );

    let first = cache.system(false).await;
    assert!(
        first.get("error").and_then(Value::as_str).is_some(),
        "a timed-out probe answers with an error dict: {first:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = cache.system(false).await;
    assert!(second.get("error").and_then(Value::as_str).is_some());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a failure is never cached, so the next call probes again"
    );
}

#[tokio::test]
async fn failed_probe_is_retried_next_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = FailingProbe {
        calls: Arc::clone(&calls),
    };
    let cache = HardwareCache::new(Arc::new(probe), CACHE_TTL, PROBE_TIMEOUT, manual_clock().0);

    let first = cache.system(false).await;
    let message = first
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("error dict expected, got {first:?}"));
    assert_eq!(message, "powershell exited with status 1");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = cache.system(false).await;
    assert!(second.get("error").and_then(Value::as_str).is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 2, "the failure was retried");
}

/// A caller that was waiting on someone else's probe must get that probe's
/// failure (not a new one and not a hang), and the failure still must not be
/// cached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_caller_shares_a_failed_probe_and_the_failure_is_not_cached() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = DelayedFailingProbe {
        calls: Arc::clone(&calls),
        delay: Duration::from_millis(200),
    };
    let cache = Arc::new(HardwareCache::new(
        Arc::new(probe),
        CACHE_TTL,
        PROBE_TIMEOUT,
        manual_clock().0,
    ));

    let leader = tokio::spawn({
        let cache = Arc::clone(&cache);
        async move { cache.system(true).await }
    });
    // Wait until the leader is inside the probe, so the next caller registers
    // as a waiter instead of starting a probe of its own.
    while calls.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let waiter = tokio::spawn({
        let cache = Arc::clone(&cache);
        async move { cache.system(true).await }
    });

    let leader_result = leader.await.expect("leader task");
    let waiter_result = waiter.await.expect("waiter task");
    assert_eq!(
        leader_result.get("error").and_then(Value::as_str),
        Some("powershell exited with status 1"),
        "the leader reports the failure"
    );
    assert_eq!(
        waiter_result.get("error").and_then(Value::as_str),
        Some("powershell exited with status 1"),
        "the waiting caller shares the same failure"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the waiter did not start a second probe"
    );

    let third = cache.system(true).await;
    assert!(third.get("error").and_then(Value::as_str).is_some());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the failure is not cached, so the next call probes again"
    );
}

#[test]
fn cim_json_parses_to_python_key_order() {
    let integrated = detect(CIM_INTEGRATED_AMD, None);
    let mut want = WINDOWS_KEYS.to_vec();
    want.push("gpu_only");
    assert_eq!(keys(&integrated), want, "integrated AMD key order");

    let nvidia = detect(CIM_NVIDIA_CAPPED, Some(NVIDIA_8188));
    let mut want = WINDOWS_KEYS.to_vec();
    want.extend(["gpus", "gpu_only"]);
    assert_eq!(keys(&nvidia), want, "NVIDIA key order");

    assert_eq!(
        integrated.get("cpu_cores"),
        Some(&json!(16)),
        "_as_int coerces the float Sum to an int"
    );
    assert_eq!(integrated.get("total_ram_gb"), Some(&json!(15.6)));
    assert_eq!(integrated.get("available_ram_gb"), Some(&json!(9.4)));
    assert_eq!(
        integrated.get("cpu_name"),
        Some(&json!("AMD Ryzen 7 8845HS w/ Radeon 780M Graphics"))
    );
}

#[test]
fn ram_values_are_always_floats() {
    // Windows PowerShell 5.1 prints a whole-number Round without a decimal
    // point. Python's detect_system hands out floats (the oracle serializes
    // 64.0), so the dict must not switch to an int on those machines.
    let system = detect(CIM_WHOLE_NUMBER_RAM, None);
    let text = serde_json::to_string(&Value::Object(system)).expect("serialize");
    assert!(
        text.contains(r#""total_ram_gb":64.0"#),
        "total_ram_gb must serialize as a float: {text}"
    );
    assert!(
        text.contains(r#""available_ram_gb":8.0"#),
        "available_ram_gb must serialize as a float: {text}"
    );
}

#[test]
fn adapter_without_adapter_ram_still_names_the_gpu() {
    let system = detect(CIM_ADAPTER_WITHOUT_RAM, None);
    assert_eq!(system.get("has_gpu"), Some(&json!(false)));
    assert_eq!(
        system.get("gpu_name"),
        Some(&json!("AMD Radeon(TM) Graphics")),
        "an adapter with no AdapterRAM is still named"
    );
    assert_eq!(system.get("gpu_vram_gb"), Some(&Value::Null));
    assert_eq!(system.get("gpu_count"), Some(&json!(0)));
    assert_eq!(system.get("backend"), Some(&json!("cpu_x86")));
    assert_eq!(
        system.get("gpu_error"),
        Some(&json!(
            "AMD Radeon(TM) Graphics shares system memory; scored as CPU"
        ))
    );
}

#[test]
fn integrated_amd_is_cpu_scored_with_diagnostic() {
    let system = detect(CIM_INTEGRATED_AMD, None);

    assert_eq!(system.get("has_gpu"), Some(&json!(false)));
    assert_eq!(system.get("gpu_name"), Some(&json!("AMD Radeon 780M")));
    assert_eq!(system.get("gpu_vram_gb"), Some(&Value::Null));
    assert_eq!(system.get("gpu_count"), Some(&json!(0)));
    assert_eq!(system.get("backend"), Some(&json!("cpu_x86")));
    assert_eq!(
        system.get("gpu_error"),
        Some(&json!(
            "AMD Radeon 780M shares system memory; scored as CPU"
        ))
    );
    assert_eq!(system.get("homogeneous"), Some(&json!(true)));
    assert_eq!(system.get("gpu_only"), Some(&json!(false)));
    assert!(
        !system.contains_key("gpus"),
        "no gpus list without a confirmed card"
    );
    assert!(!system.contains_key("gpu_family"));
}

#[test]
fn nvidia_smi_vram_wins_over_cim_adapter_ram() {
    let system = detect(CIM_NVIDIA_CAPPED, Some(NVIDIA_8188));

    assert_eq!(system.get("has_gpu"), Some(&json!(true)));
    assert_eq!(
        system.get("gpu_name"),
        Some(&json!("NVIDIA GeForce RTX 4060 Laptop GPU"))
    );
    assert_eq!(system.get("gpu_vram_gb"), Some(&json!(8.0)));
    assert_eq!(system.get("gpu_count"), Some(&json!(1)));
    assert_eq!(system.get("backend"), Some(&json!("cuda")));
    assert_eq!(system.get("gpu_error"), Some(&Value::Null));
    assert_eq!(system.get("homogeneous"), Some(&json!(true)));
    assert_eq!(system.get("gpu_only"), Some(&json!(false)));

    let gpus = system["gpus"].as_array().expect("gpus list");
    assert_eq!(gpus.len(), 1);
    assert_eq!(gpus[0]["index"], json!(0));
    assert_eq!(gpus[0]["name"], json!("NVIDIA GeForce RTX 4060 Laptop GPU"));
    assert_eq!(
        gpus[0]["vram_gb"],
        json!(8.0),
        "per-card VRAM is MiB / 1024 rounded to one decimal, like hardware.py:548-551"
    );
}

#[test]
fn per_card_vram_is_rounded_to_one_decimal() {
    // 6141 MiB is the RTX 4050 Laptop GPU on the Stage 3 host.
    let system = detect(CIM_NVIDIA_CAPPED, Some(NVIDIA_6141));
    assert_eq!(system.get("gpu_vram_gb"), Some(&json!(6.0)));
    let gpus = system["gpus"].as_array().expect("gpus list");
    assert_eq!(gpus[0]["vram_gb"], json!(6.0), "6141 MiB -> 6.0");
}

#[test]
fn nvidia_smi_sums_cards_and_ignores_the_integrated_adapter() {
    let system = detect(CIM_NVIDIA_PLUS_INTEGRATED, Some(NVIDIA_2X24564));

    assert_eq!(system.get("has_gpu"), Some(&json!(true)));
    assert_eq!(
        system.get("gpu_name"),
        Some(&json!("NVIDIA GeForce RTX 4090")),
        "the integrated Intel adapter is ignored"
    );
    assert_eq!(system.get("gpu_count"), Some(&json!(2)));
    assert_eq!(system.get("gpu_vram_gb"), Some(&json!(48.0)));
    let gpus = system["gpus"].as_array().expect("gpus list");
    assert_eq!(gpus.len(), 2);
    assert_eq!(gpus[1]["index"], json!(1));
    assert_eq!(gpus[1]["name"], json!("NVIDIA GeForce RTX 4090"));
    assert_eq!(gpus[1]["vram_gb"], json!(24.0), "24564 MiB -> 24.0 each");
}

#[test]
fn nvidia_smi_without_numeric_memory_falls_back_to_the_adapter() {
    // Unified-memory parts print "[N/A]" for memory.total; that is not a
    // confirmed VRAM reading, so the adapter rule applies.
    let system = detect(CIM_INTEGRATED_AMD, Some("[N/A], NVIDIA GB10\n"));
    assert_eq!(system.get("has_gpu"), Some(&json!(false)));
    assert_eq!(system.get("gpu_name"), Some(&json!("AMD Radeon 780M")));
    assert_eq!(system.get("backend"), Some(&json!("cpu_x86")));
}

#[tokio::test]
async fn fixed_probe_replays_case_103_profile() {
    let path = repo_root().join("rust/stage4/profiles/case-103.json");
    let probe = fixed_probe_from_file(&path).expect("case-103 profile");
    let cache = HardwareCache::new(Arc::new(probe), CACHE_TTL, PROBE_TIMEOUT, manual_clock().0);

    let system = cache.system(false).await;
    let want: System =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read case-103 profile"))
            .expect("parse case-103 profile");

    assert_eq!(keys(&system), keys(&want), "profile key order preserved");
    assert_eq!(
        serde_json::to_string(&Value::Object(system)).expect("serialize"),
        serde_json::to_string(&Value::Object(want)).expect("serialize"),
        "the fixed probe replays the profile verbatim"
    );
}

#[test]
fn windows_system_dict_feeds_rank_models_for_every_fixture() {
    struct Fixture {
        label: &'static str,
        cim: &'static str,
        nvidia: Option<&'static str>,
        run_mode: &'static str,
    }

    let fixtures = [
        Fixture {
            label: "cpu-only",
            cim: CIM_CPU_ONLY,
            nvidia: None,
            run_mode: "cpu_only",
        },
        Fixture {
            label: "integrated-amd",
            cim: CIM_INTEGRATED_AMD,
            nvidia: None,
            run_mode: "cpu_only",
        },
        Fixture {
            label: "nvidia",
            cim: CIM_NVIDIA_CAPPED,
            nvidia: Some(NVIDIA_8188),
            run_mode: "gpu",
        },
        Fixture {
            label: "nvidia-plus-integrated",
            cim: CIM_NVIDIA_PLUS_INTEGRATED,
            nvidia: Some(NVIDIA_2X24564),
            run_mode: "gpu",
        },
    ];

    for fixture in fixtures {
        let system = detect(fixture.cim, fixture.nvidia);
        let rows = rank_models(
            &system,
            &RankOptions {
                limit: 5,
                ..RankOptions::default()
            },
        );
        assert_eq!(rows.len(), 5, "{}: five ranked rows", fixture.label);
        for row in &rows {
            assert!(
                row.get("run_mode").and_then(Value::as_str).is_some(),
                "{}: every row carries a run_mode: {row:?}",
                fixture.label
            );
        }

        let small = rank_models(
            &system,
            &RankOptions {
                limit: 1,
                search: Some("tiny-random-LlamaForCausalLM".to_string()),
                ..RankOptions::default()
            },
        );
        assert_eq!(
            small.len(),
            1,
            "{}: the small model is ranked",
            fixture.label
        );
        assert_eq!(
            small[0]["run_mode"], fixture.run_mode,
            "{}: run mode for the small model",
            fixture.label
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_runs_off_the_async_thread() {
    let calls = Arc::new(AtomicUsize::new(0));
    let probe = CountingProbe {
        calls: Arc::clone(&calls),
        delay: Duration::from_millis(200),
    };
    let cache = Arc::new(HardwareCache::new(
        Arc::new(probe),
        CACHE_TTL,
        PROBE_TIMEOUT,
        manual_clock().0,
    ));

    let call = tokio::spawn({
        let cache = Arc::clone(&cache);
        async move { cache.system(false).await }
    });
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(10)).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(100),
        "a blocking probe delayed a 10 ms timer to {elapsed:?}"
    );

    let system = call.await.expect("join");
    assert_eq!(system.get("cpu_cores"), Some(&json!(16)));
}

// Manual only: spawns the real PowerShell probe on this machine. Prints field
// names, never their values.
#[cfg(windows)]
#[test]
#[ignore = "manual: spawns PowerShell and nvidia-smi on this machine"]
fn real_probe_reports_this_machine() {
    use nexus_desktop::core::cookbook::hardware::WindowsProbe;

    let probe = WindowsProbe::discover();
    let system = probe.probe().expect("real probe");
    let mut names: Vec<&str> = keys(&system);
    names.sort_unstable();
    println!("real probe fields: {}", names.join(", "));
    for required in WINDOWS_KEYS {
        assert!(
            system.contains_key(*required),
            "real probe is missing {required}"
        );
    }
    // RAM and core count are the only readings echoed, as the brief requires.
    println!(
        "real probe RAM: total_ram_gb present={} available_ram_gb present={} cpu_cores present={}",
        system.contains_key("total_ram_gb"),
        system.contains_key("available_ram_gb"),
        system.contains_key("cpu_cores")
    );
}
