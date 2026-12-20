// Windows hardware probe and the cache in front of it, ported from
// `backend/services/cookbook/hwfit/hardware.py` (`_detect_windows`,
// `detect_system`, `CACHE_TTL`).
//
// The probe is blocking: it starts PowerShell and nvidia-smi at absolute paths,
// bounds each child to ten seconds (killing it on timeout) and caps stdout at
// 64 KiB. The cache runs the probe on `spawn_blocking` so the async runtime
// never waits on a process, coalesces concurrent callers into one probe, keeps
// a successful snapshot for 24 hours, never caches a failure, and lets
// `fresh` (the UI's Rescan) bypass the cache.
//
// GPU rules (binding): an adapter is only a GPU when nvidia-smi confirms its
// memory. Anything else - the Radeon 780M, Intel Arc, a WMI row on its own - is
// scored as CPU with the adapter name kept visible and a diagnostic in
// `gpu_error`. Shared system memory is never counted as VRAM, an integrated
// adapter next to an NVIDIA card is ignored, and an adapter name never implies
// acceleration.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, watch};

use super::fit::System;
use super::models::py_round;

/// `CACHE_TTL` from `hardware.py:8`: successful snapshots live 24 hours.
pub const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The whole probe is bounded to ten seconds; a child that overruns is killed.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Probe stdout is capped so a runaway PowerShell cannot exhaust memory.
pub const MAX_PROBE_OUTPUT: usize = 64 * 1024;

/// One hardware reading. Blocking on purpose: every caller runs it inside
/// `tokio::task::spawn_blocking` through `HardwareCache`.
pub trait HardwareProbe: Send + Sync {
    fn probe(&self) -> Result<System, String>;
}

/// Replays one recorded system dict. Replay only: it never touches the machine.
pub struct FixedProbe(pub System);

impl HardwareProbe for FixedProbe {
    fn probe(&self) -> Result<System, String> {
        Ok(self.0.clone())
    }
}

/// Loads a recorded system dict (a profile from `rust/stage4/profiles`) for
/// `FixedProbe`. Replay only.
pub fn fixed_probe_from_file(path: &Path) -> Result<FixedProbe, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    match value {
        Value::Object(system) => Ok(FixedProbe(system)),
        _ => Err(format!("{} is not a JSON object", path.display())),
    }
}

/// The real probe: Windows PowerShell for RAM, CPU and adapters, plus
/// nvidia-smi (when installed) for confirmed VRAM.
#[derive(Clone, Debug)]
pub struct WindowsProbe {
    pub powershell: PathBuf,
    pub nvidia_smi: Option<PathBuf>,
}

impl WindowsProbe {
    /// Resolves both executables by absolute path only. There is no `PATH`
    /// lookup: a binary planted earlier on `PATH` must never be run.
    pub fn discover() -> Self {
        let system_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let program_files = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        let powershell = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let nvidia_smi = [
            system_root.join(r"System32\nvidia-smi.exe"),
            program_files.join(r"NVIDIA Corporation\NVSMI\nvidia-smi.exe"),
        ]
        .into_iter()
        .find(|candidate| candidate.is_file());
        Self {
            powershell,
            nvidia_smi,
        }
    }
}

impl HardwareProbe for WindowsProbe {
    fn probe(&self) -> Result<System, String> {
        let started = Instant::now();
        let cim = run_bounded(
            &self.powershell,
            &POWERSHELL_ARGUMENTS,
            PROBE_TIMEOUT,
            MAX_PROBE_OUTPUT,
        )?;
        // nvidia-smi only ever refines the result: an absent, failed or silent
        // nvidia-smi is not an error, it just means no card is confirmed.
        let nvidia = self.nvidia_smi.as_deref().and_then(|executable| {
            let budget = PROBE_TIMEOUT.saturating_sub(started.elapsed());
            if budget.is_zero() {
                return None;
            }
            run_bounded(executable, &NVIDIA_SMI_ARGUMENTS, budget, MAX_PROBE_OUTPUT).ok()
        });
        system_from_probe_output(&cim, nvidia.as_deref())
    }
}

/// The hardware query from `hardware.py:470-504` with PowerShell's own
/// nvidia-smi call removed (it resolved through `PATH`; the Rust probe runs
/// nvidia-smi at a discovered absolute path instead) and one addition: every
/// `Win32_VideoController` row as `"AdapterRAM|Name"`.
///
/// The flat pairs are needed because the binding rule keeps an adapter visible
/// even when WMI reports no `AdapterRAM` (the Radeon 780M case, and the reason
/// hardware.py's `AdapterRAM -gt 0` filter cannot be reused verbatim).
const POWERSHELL_PROBE: &str = concat!(
    "$r = @{}; ",
    "$os = Get-CimInstance Win32_OperatingSystem; ",
    "$r.ram_gb = [math]::Round($os.TotalVisibleMemorySize / 1048576, 1); ",
    "$r.avail_gb = [math]::Round($os.FreePhysicalMemory / 1048576, 1); ",
    "$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1; ",
    "$r.cpu_name = $cpu.Name; ",
    "$r.cpu_cores = (Get-CimInstance Win32_Processor | Measure-Object -Property NumberOfLogicalProcessors -Sum).Sum; ",
    "$r.arch = $cpu.AddressWidth; ",
    "$r.adapters = @(Get-CimInstance Win32_VideoController | ForEach-Object { \"$($_.AdapterRAM)|$($_.Name)\" }); ",
    "$r | ConvertTo-Json -Compress"
);

const POWERSHELL_ARGUMENTS: [&str; 4] = [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    POWERSHELL_PROBE,
];

/// `hardware.py:481`: memory.total in MiB plus the card name, no header, no
/// units.
const NVIDIA_SMI_ARGUMENTS: [&str; 2] = [
    "--query-gpu=memory.total,name",
    "--format=csv,noheader,nounits",
];

/// Maps one PowerShell/system output and one optional nvidia-smi listing onto
/// the dict `_detect_windows` returns for Windows, key order included:
/// the eleven `_detect_windows` keys, then `gpus` for confirmed NVIDIA cards,
/// then the `gpu_only` flag `fit.py` reads.
///
/// `Err` means basic memory detection failed; the cache turns that into an
/// `{"error": ...}` system dict and never caches it.
pub fn system_from_probe_output(
    cim_json: &str,
    nvidia_smi_csv: Option<&str>,
) -> Result<System, String> {
    let value: Value = serde_json::from_str(cim_json.trim())
        .map_err(|error| format!("cannot parse Windows probe output: {error}"))?;
    let cim = value
        .as_object()
        .ok_or_else(|| "Windows probe output is not a JSON object".to_string())?;

    let total_ram = cim.get("ram_gb").and_then(Value::as_f64).unwrap_or(0.0);
    if total_ram <= 0.0 {
        return Err("basic memory detection failed: no RAM reading".to_string());
    }
    // Windows PowerShell 5.1 prints a whole-number Round as `64` where pwsh
    // prints `64.0`. Python's detect_system always hands out floats and the
    // oracle compares int versus float, so both RAM readings are normalized.
    let total_ram = Value::from(total_ram);
    let available_ram = Value::from(cim.get("avail_gb").and_then(Value::as_f64).unwrap_or(0.0));
    let cpu_cores = as_int(cim.get("cpu_cores"), 1);
    let cpu_name = cim
        .get("cpu_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let cards = nvidia_smi_cards(nvidia_smi_csv);

    let mut system = Map::new();
    system.insert("total_ram_gb".to_string(), total_ram);
    system.insert("available_ram_gb".to_string(), available_ram);
    system.insert("cpu_cores".to_string(), Value::from(cpu_cores));
    system.insert("cpu_name".to_string(), Value::from(cpu_name));

    if cards.is_empty() {
        // No confirmed card: score on the CPU and keep the adapter visible.
        let adapter = adapter_name(cim);
        system.insert("has_gpu".to_string(), Value::from(false));
        system.insert(
            "gpu_name".to_string(),
            adapter.clone().map(Value::from).unwrap_or(Value::Null),
        );
        system.insert("gpu_vram_gb".to_string(), Value::Null);
        system.insert("gpu_count".to_string(), Value::from(0));
        system.insert("backend".to_string(), Value::from("cpu_x86"));
        system.insert("homogeneous".to_string(), Value::from(true));
        system.insert(
            "gpu_error".to_string(),
            adapter
                .map(|adapter| {
                    Value::from(format!("{adapter} shares system memory; scored as CPU"))
                })
                .unwrap_or(Value::Null),
        );
    } else {
        // Independently usable VRAM only: nvidia-smi's MiB / 1024, summed over
        // the cards it confirmed. The Radeon/Arc adapter is ignored here.
        let total_vram = py_round(cards.iter().map(|card| card.vram_gb).sum::<f64>(), 1);
        system.insert("has_gpu".to_string(), Value::from(true));
        system.insert("gpu_name".to_string(), Value::from(cards[0].name.clone()));
        system.insert("gpu_vram_gb".to_string(), Value::from(total_vram));
        system.insert("gpu_count".to_string(), Value::from(cards.len() as i64));
        system.insert("backend".to_string(), Value::from("cuda"));
        system.insert("homogeneous".to_string(), Value::from(true));
        system.insert("gpu_error".to_string(), Value::Null);
        system.insert(
            "gpus".to_string(),
            Value::Array(
                cards
                    .iter()
                    .enumerate()
                    .map(|(index, card)| {
                        // Per-card VRAM is rounded to one decimal like
                        // hardware.py:548-551; the summed `gpu_vram_gb` above
                        // keeps the full precision of the MiB readings.
                        json!({
                            "index": index,
                            "name": card.name,
                            "vram_gb": py_round(card.vram_gb, 1),
                        })
                    })
                    .collect(),
            ),
        );
    }
    // `fit.py:316` reads this for the VRAM-only scoring mode, which the Windows
    // probe never claims.
    system.insert("gpu_only".to_string(), Value::from(false));
    Ok(system)
}

/// One card as nvidia-smi reports it.
struct NvidiaCard {
    name: String,
    vram_gb: f64,
}

/// `_detect_nvidia`'s row parsing, restricted to confirmed memory: a row with
/// `[N/A]` or `Not Supported` (unified-memory parts) confirms nothing, so it
/// falls through to the adapter rule instead of becoming a GPU.
fn nvidia_smi_cards(csv: Option<&str>) -> Vec<NvidiaCard> {
    let Some(csv) = csv else {
        return Vec::new();
    };
    let mut cards = Vec::new();
    for line in csv.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (memory, name) = line.split_once(',').unwrap_or((line, ""));
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let Ok(mib) = memory.trim().parse::<f64>() else {
            continue;
        };
        if !mib.is_finite() || mib <= 0.0 {
            continue;
        }
        cards.push(NvidiaCard {
            name: name.to_string(),
            vram_gb: mib / 1024.0,
        });
    }
    cards
}

/// The adapter to keep visible when no card is confirmed: the first one with
/// dedicated memory, else the first named one (that is the Radeon 780M case).
/// A probe that omits the `adapters` list falls back to `_detect_windows`' own
/// `gpu_name` field.
fn adapter_name(cim: &Map<String, Value>) -> Option<String> {
    if let Some(adapters) = cim.get("adapters").and_then(Value::as_array) {
        let mut first_named = None;
        for adapter in adapters {
            let Some(text) = adapter.as_str() else {
                continue;
            };
            let (memory, name) = text.split_once('|').unwrap_or(("", text));
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if memory.trim().parse::<f64>().is_ok_and(|mib| mib > 0.0) {
                return Some(name.to_string());
            }
            first_named.get_or_insert_with(|| name.to_string());
        }
        if first_named.is_some() {
            return first_named;
        }
    }
    cim.get("gpu_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// `_as_int(v, default)` from `hardware.py:522-526`: PowerShell's
/// `Measure-Object` sums arrive as floats and must become ints.
fn as_int(value: Option<&Value>, default: i64) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|float| float.is_finite())
                    .map(|float| float as i64)
            })
            .unwrap_or(default),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(default),
        _ => default,
    }
}

/// A failure is reported as a system dict carrying `error`, exactly like the
/// probe failure dict in `detect_system`.
fn error_system(message: &str) -> System {
    let mut system = Map::new();
    system.insert("error".to_string(), Value::from(message));
    system
}

/// The snapshot cache in front of a `HardwareProbe`.
pub struct HardwareCache {
    inner: Arc<Inner>,
}

/// Everything the probe task and the callers share. Kept behind one `Arc` so a
/// probe started by one caller keeps running even if that caller goes away.
struct Inner {
    probe: Arc<dyn HardwareProbe>,
    ttl: Duration,
    timeout: Duration,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    state: Mutex<CacheState>,
}

struct CacheState {
    /// Last successful snapshot and the clock reading it was taken at.
    snapshot: Option<(Instant, System)>,
    /// Last completed result (success or failure) and its generation, so a
    /// caller that waited for a probe shares its answer.
    last_result: Option<(u64, System)>,
    /// Bumped once per completed probe.
    generation: u64,
    in_flight: bool,
    /// Ticks on every completion; waiters watch this alongside `generation`.
    completed: watch::Sender<u64>,
}

impl HardwareCache {
    pub fn new(
        probe: Arc<dyn HardwareProbe>,
        ttl: Duration,
        timeout: Duration,
        clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                probe,
                ttl,
                timeout,
                clock,
                state: Mutex::new(CacheState {
                    snapshot: None,
                    last_result: None,
                    generation: 0,
                    in_flight: false,
                    completed: watch::channel(0).0,
                }),
            }),
        }
    }

    /// The system dict for this machine. `fresh` is the Rescan bypass: it
    /// always probes, unless a probe is already running, in which case it
    /// shares that probe instead of starting a second PowerShell.
    pub async fn system(&self, fresh: bool) -> System {
        let inner = Arc::clone(&self.inner);
        loop {
            // Registering for the completion happens under the same lock that
            // observes `in_flight`, so a probe finishing between the check and
            // the wait cannot be missed.
            let (mut waited, mut completed) = {
                let mut state = inner.state.lock().await;
                if !fresh {
                    if let Some((at, snapshot)) = &state.snapshot {
                        if (inner.clock)().saturating_duration_since(*at) < inner.ttl {
                            return snapshot.clone();
                        }
                    }
                }
                if !state.in_flight {
                    // One task per probe, independent of this caller: a caller
                    // that goes away must not leave the snapshot half-written
                    // or the next caller waiting forever.
                    state.in_flight = true;
                    let task = Arc::clone(&inner);
                    tokio::spawn(async move { task.probe_and_record().await });
                }
                (state.generation, state.completed.subscribe())
            };

            // Share the in-flight probe's result instead of starting another.
            loop {
                if completed.changed().await.is_err() {
                    return error_system("hardware probe stopped without a result");
                }
                let state = inner.state.lock().await;
                if state.generation > waited {
                    return state
                        .last_result
                        .as_ref()
                        .map(|(_, result)| result.clone())
                        .unwrap_or_else(|| error_system("hardware probe ended without a result"));
                }
                if !state.in_flight {
                    break;
                }
                waited = state.generation;
                completed = state.completed.subscribe();
            }
        }
    }
}

impl Inner {
    /// Runs one probe and records its result. Failures are answered but never
    /// cached, so the next call tries again.
    async fn probe_and_record(self: Arc<Self>) {
        let outcome = self.run_probe().await;
        let result = match &outcome {
            Ok(system) => system.clone(),
            Err(message) => error_system(message),
        };
        let mut state = self.state.lock().await;
        state.generation += 1;
        let generation = state.generation;
        if let Ok(system) = &outcome {
            state.snapshot = Some(((self.clock)(), system.clone()));
        }
        state.last_result = Some((generation, result));
        state.in_flight = false;
        let completed = state.completed.clone();
        drop(state);
        let _ = completed.send(generation);
    }

    /// The blocking probe, off the async runtime and bounded by the timeout.
    /// `Err` is the failure message the caller reports; it is never cached.
    async fn run_probe(&self) -> Result<System, String> {
        let probe = Arc::clone(&self.probe);
        let task = tokio::task::spawn_blocking(move || probe.probe());
        match tokio::time::timeout(self.timeout, task).await {
            Ok(Ok(Ok(system))) => Ok(system),
            Ok(Ok(Err(message))) => Err(message),
            Ok(Err(error)) => Err(format!("hardware probe stopped: {error}")),
            Err(_) => Err(format!(
                "hardware probe timed out after {} ms",
                self.timeout.as_millis()
            )),
        }
    }
}

/// A child command with no console window. The desktop app is a GUI-subsystem
/// binary, so a plain spawn of powershell.exe or nvidia-smi would flash a
/// console window on every probe. Same pattern as `attendance/verify.rs`.
///
/// There is no test for the flag itself: `std::os::windows::process::CommandExt`
/// is a setter with no getter, and `Command` exposes only `get_program`/`get_args`,
/// so creation flags cannot be read back and asserted. The spawn site is kept in
/// this one function so the flag cannot be missed at a second call site.
fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Runs one child process with a hard timeout, a capped stdout read and no
/// inherited stdin/stderr, and returns its stdout as text.
fn run_bounded(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Result<String, String> {
    let mut child = command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", program.display()))?;
    let Some(stdout) = child.stdout.take() else {
        stop(&mut child);
        return Err(format!("{} has no stdout pipe", program.display()));
    };

    // The read happens on its own thread so the wait below can time out and
    // kill the child instead of blocking on a hung process.
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = stdout.take(max_bytes as u64 + 1);
        let mut buffer = Vec::new();
        let outcome = reader.read_to_end(&mut buffer).map(|_| buffer);
        let _ = sender.send(outcome);
    });

    let output = match receiver.recv_timeout(timeout) {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            stop(&mut child);
            return Err(format!("cannot read {}: {error}", program.display()));
        }
        Err(_) => {
            stop(&mut child);
            return Err(format!(
                "{} timed out after {} ms",
                program.display(),
                timeout.as_millis()
            ));
        }
    };
    if output.len() > max_bytes {
        stop(&mut child);
        return Err(format!(
            "{} wrote more than {max_bytes} bytes",
            program.display()
        ));
    }
    let status = child
        .wait()
        .map_err(|error| format!("cannot wait for {}: {error}", program.display()))?;
    if !status.success() {
        return Err(format!("{} exited with {status}", program.display()));
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Kills a child that overran its budget (or its output cap) and reaps it.
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}
