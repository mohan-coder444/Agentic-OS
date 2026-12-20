// Fit scoring and ranking, ported value for value from
// `backend/services/cookbook/hwfit/fit.py` (Stage 4). Every number that Python
// rounded goes through [`py_round`], and the four subscores keep Python's
// int-versus-float kind: `min(100, x)` is an int when `x` reaches 100, so a
// speed score of exactly 100 serializes as `100`, never `100.0`.

use std::cmp::Ordering;
use std::sync::OnceLock;

use serde_json::{Map, Value};

use super::models::{
    Boundary, QUANT_BYTES_PER_PARAM, QUANT_QUALITY_PENALTY, QUANT_SPEED_MULT, active_params_b,
    catalog, estimate_memory_gb_f64, has_bounded, infer_use_case, is_prequantized, params_b,
    py_round, quant_value, truthy,
};

/// The `system` dict `detect_system` returns, key order included.
pub type System = Map<String, Value>;

/// `GPU_BANDWIDTH` from `fit.py:9-31`, insertion order included.
const GPU_BANDWIDTH: &[(&str, f64)] = &[
    ("5090", 1792.0),
    ("5080", 960.0),
    ("5070 ti", 896.0),
    ("5070", 672.0),
    ("5060 ti", 448.0),
    ("5060", 256.0),
    ("4090", 1008.0),
    ("4080 super", 736.0),
    ("4080", 717.0),
    ("4070 ti super", 672.0),
    ("4070 ti", 504.0),
    ("4070 super", 504.0),
    ("4070", 504.0),
    ("4060 ti", 288.0),
    ("4060", 272.0),
    ("3090 ti", 1008.0),
    ("3090", 936.0),
    ("3080 ti", 912.0),
    ("3080", 760.0),
    ("3070 ti", 608.0),
    ("3070", 448.0),
    ("3060 ti", 448.0),
    ("3060", 360.0),
    ("2080 ti", 616.0),
    ("2080 super", 496.0),
    ("2080", 448.0),
    ("2070 super", 448.0),
    ("2070", 448.0),
    ("2060 super", 448.0),
    ("2060", 336.0),
    ("1660 ti", 288.0),
    ("1660 super", 336.0),
    ("1660", 192.0),
    ("1650 super", 192.0),
    ("1650", 128.0),
    ("h100 sxm", 3350.0),
    ("h100", 2039.0),
    ("h200", 4800.0),
    ("a100 sxm", 2039.0),
    ("a100", 1555.0),
    ("l40s", 864.0),
    ("l40", 864.0),
    ("l4", 300.0),
    ("a10g", 600.0),
    ("a10", 600.0),
    ("t4", 320.0),
    ("v100 sxm", 900.0),
    ("v100", 897.0),
    ("a6000", 768.0),
    ("a5000", 768.0),
    ("a4000", 448.0),
    ("7900 xtx", 960.0),
    ("7900 xt", 800.0),
    ("7900 gre", 576.0),
    ("7800 xt", 624.0),
    ("7700 xt", 432.0),
    ("7600", 288.0),
    ("6950 xt", 576.0),
    ("6900 xt", 512.0),
    ("6800 xt", 512.0),
    ("6800", 512.0),
    ("6700 xt", 384.0),
    ("6600 xt", 256.0),
    ("6600", 224.0),
    ("mi300x", 5300.0),
    ("mi300", 5300.0),
    ("mi250x", 3277.0),
    ("mi250", 3277.0),
    ("mi210", 1638.0),
    ("mi100", 1229.0),
    ("9070 xt", 624.0),
    ("9070", 488.0),
    ("9060 xt", 322.0),
    ("9060", 322.0),
    ("m1 ultra", 800.0),
    ("m1 max", 400.0),
    ("m1 pro", 200.0),
    ("m1", 68.0),
    ("m2 ultra", 800.0),
    ("m2 max", 400.0),
    ("m2 pro", 200.0),
    ("m2", 100.0),
    ("m3 ultra", 800.0),
    ("m3 max", 300.0),
    ("m3 pro", 150.0),
    ("m3", 100.0),
    ("m4 max", 546.0),
    ("m4 pro", 273.0),
    ("m4", 120.0),
    ("m5 max", 546.0),
    ("m5 pro", 273.0),
    ("m5", 150.0),
];

/// `_BW_KEYS_SORTED`: longest key first so "m4 max" is tried before "m4". The
/// sort is stable, like Python's `sorted(..., key=len, reverse=True)`.
static BANDWIDTH_KEYS: OnceLock<Vec<(&'static str, f64)>> = OnceLock::new();

/// `QUANT` formats that are native HF/vLLM repos rather than GGUF tiers. Used
/// both by `analyze_model` and by the ranking filters in `fit.py:345`/`571`.
const NATIVE_QUANT_PREFIXES: &[&str] = &[
    "AWQ-", "GPTQ-", "FP8", "FP4", "NVFP4", "MXFP4", "NF4", "INT4", "INT8", "W4A16", "W8A8",
    "W8A16",
];

/// `is_gguf_quant` prefixes from `fit.py:332`.
const GGUF_QUANT_PREFIXES: &[&str] = &["Q2", "Q3", "Q4", "Q5", "Q6", "Q8", "IQ", "F16", "F32"];

/// `fit.py:380`: GGUF tiers that vLLM/SGLang cannot serve on a 2+ GPU rig.
const MULTI_GPU_QUANT_PREFIXES: &[&str] = &["Q2", "Q3", "Q4", "Q5", "Q6", "Q8", "IQ"];

/// `USE_CASE_WEIGHTS` from `fit.py:40-49`.
const USE_CASE_WEIGHTS: &[(&str, [f64; 4])] = &[
    ("general", [0.45, 0.30, 0.15, 0.10]),
    ("coding", [0.50, 0.20, 0.15, 0.15]),
    ("reasoning", [0.55, 0.15, 0.15, 0.15]),
    ("chat", [0.40, 0.35, 0.15, 0.10]),
    ("multimodal", [0.50, 0.20, 0.15, 0.15]),
    ("embedding", [0.30, 0.40, 0.20, 0.10]),
    ("tts", [0.40, 0.35, 0.15, 0.10]),
    ("stt", [0.40, 0.35, 0.15, 0.10]),
];

/// `SPEED_TARGET` from `fit.py:51-54`.
const SPEED_TARGET: &[(&str, f64)] = &[
    ("general", 40.0),
    ("coding", 40.0),
    ("multimodal", 40.0),
    ("chat", 40.0),
    ("reasoning", 25.0),
    ("embedding", 200.0),
    ("tts", 40.0),
    ("stt", 40.0),
];

/// `CONTEXT_TARGET` from `fit.py:56-60`.
const CONTEXT_TARGET: &[(&str, i64)] = &[
    ("general", 4096),
    ("chat", 4096),
    ("coding", 8192),
    ("reasoning", 8192),
    ("multimodal", 4096),
    ("embedding", 512),
    ("tts", 2048),
    ("stt", 2048),
];

/// Ranking options, matching the keyword arguments of `rank_models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankOptions {
    pub use_case: Option<String>,
    pub limit: usize,
    pub search: Option<String>,
    pub sort: String,
    pub quant: Option<String>,
    pub target_context: Option<i64>,
    pub fit_only: bool,
}

impl Default for RankOptions {
    fn default() -> Self {
        Self {
            use_case: None,
            limit: 50,
            search: None,
            sort: "score".to_string(),
            quant: None,
            target_context: None,
            fit_only: false,
        }
    }
}

/// A Python number that remembers whether it is an int or a float, because the
/// rows are compared and serialized with that distinction intact.
#[derive(Clone, Copy, Debug)]
enum Score {
    Int(i64),
    Float(f64),
}

impl Score {
    fn value(self) -> f64 {
        match self {
            Score::Int(value) => value as f64,
            Score::Float(value) => value,
        }
    }

    /// Python `round(value, ndigits)`: an int stays an int.
    fn rounded(self, ndigits: i32) -> Score {
        match self {
            Score::Int(value) => Score::Int(value),
            Score::Float(value) => Score::Float(py_round(value, ndigits)),
        }
    }

    fn add(self, amount: i64) -> Score {
        match self {
            Score::Int(value) => Score::Int(value + amount),
            Score::Float(value) => Score::Float(value + amount as f64),
        }
    }

    fn to_value(self) -> Value {
        match self {
            Score::Int(value) => Value::from(value),
            Score::Float(value) => Value::from(value),
        }
    }
}

/// A context length that remembers whether Python kept it as an int or a float.
/// `model.get("context_length", 4096)` passes catalog numbers through verbatim,
/// so `8192.0` stays a float through `min(...)`, `// 2`, the memory estimate and
/// the emitted row.
#[derive(Clone, Copy, Debug)]
enum Ctx {
    Int(i64),
    Float(f64),
}

impl Ctx {
    fn as_f64(self) -> f64 {
        match self {
            Ctx::Int(value) => value as f64,
            Ctx::Float(value) => value,
        }
    }

    /// Python `ctx // 2`, which keeps the kind. Context lengths are positive, so
    /// floor and truncation agree for the int arm.
    fn half(self) -> Ctx {
        match self {
            Ctx::Int(value) => Ctx::Int(value / 2),
            Ctx::Float(value) => Ctx::Float((value / 2.0).floor()),
        }
    }

    fn to_value(self) -> Value {
        match self {
            Ctx::Int(value) => Value::from(value),
            Ctx::Float(value) => Value::from(value),
        }
    }
}

fn model_name(model: &Value) -> &str {
    model.get("name").and_then(Value::as_str).unwrap_or("")
}

fn system_number(system: &System, key: &str) -> f64 {
    system.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// `_lookup_bandwidth`: the first (longest) GPU_BANDWIDTH key contained in the
/// lower-cased GPU name.
fn lookup_bandwidth(gpu_name: Option<&str>) -> Option<f64> {
    let gpu_name = gpu_name?;
    if gpu_name.is_empty() {
        return None;
    }
    let name = gpu_name.to_lowercase();
    BANDWIDTH_KEYS
        .get_or_init(|| {
            let mut keys: Vec<(&'static str, f64)> = GPU_BANDWIDTH.to_vec();
            keys.sort_by_key(|key| std::cmp::Reverse(key.0.len()));
            keys
        })
        .iter()
        .find(|(key, _)| name.contains(*key))
        .map(|(_, bandwidth)| *bandwidth)
}

/// `FALLBACK_K.get(backend, 70)`: the backend string is read literally. `"mps"`
/// is not `"metal"` here; only the GGUF-only filter treats them alike.
fn fallback_k(backend: Option<&str>) -> f64 {
    match backend {
        Some("cuda") => 220.0,
        Some("rocm") => 180.0,
        Some("metal") => 150.0,
        Some("cpu_arm") => 90.0,
        _ => 70.0,
    }
}

/// `_estimate_speed`: tok/s, using active params for MoE and a harmonic blend of
/// GPU and system-RAM bandwidth when part of the model spills to CPU RAM.
fn estimate_speed(
    model: &Value,
    quant: &str,
    run_mode: &str,
    system: &System,
    offload_frac: f64,
) -> f64 {
    let pb = active_params_b(model);
    let is_moe = truthy(model.get("is_moe"));
    let bandwidth = lookup_bandwidth(system.get("gpu_name").and_then(Value::as_str));
    let backend = system.get("backend").and_then(Value::as_str);

    if let Some(bandwidth) = bandwidth.filter(|value| *value != 0.0) {
        if run_mode == "gpu" || run_mode == "cpu_offload" {
            let bytes_per_param = quant_value(QUANT_BYTES_PER_PARAM, quant).unwrap_or(0.5);
            let model_gb = pb * bytes_per_param;
            if model_gb <= 0.0 {
                return 0.0;
            }
            let efficiency = 0.55;
            if run_mode == "cpu_offload" {
                // Dual-channel DDR4-3200 ≈ 50 GB/s; if the fraction is unknown
                // (legacy callers pass 0) assume a meaningful spill.
                let cpu_bandwidth = 55.0;
                let mut fraction = offload_frac.clamp(0.0, 1.0);
                if fraction <= 0.0 {
                    fraction = 0.5;
                }
                let effective = 1.0 / (fraction / cpu_bandwidth + (1.0 - fraction) / bandwidth);
                let raw_tps = (effective / model_gb) * efficiency;
                return raw_tps * if is_moe { 0.8 } else { 1.0 };
            }
            let raw_tps = (bandwidth / model_gb) * efficiency;
            return raw_tps * if is_moe { 0.8 } else { 1.0 };
        }
    }

    let k = fallback_k(backend);
    if pb <= 0.0 {
        return 0.0;
    }
    let speed_multiplier = quant_value(QUANT_SPEED_MULT, quant).unwrap_or(1.0);
    k / pb * speed_multiplier
}

/// `_architecture_bonus`: a small bonus so current families do not score like
/// Qwen2/Llama-era entries of the same size. Returns an int, like Python.
fn architecture_bonus(model: &Value) -> i64 {
    let name = model_name(model).to_lowercase();
    let architecture = model
        .get("architecture")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let text = format!("{name} {architecture}");

    if text.contains("qwen3.6") || text.contains("qwen3_6") {
        return 9;
    }
    if text.contains("qwen3.5") || text.contains("qwen3_5") {
        return 8;
    }
    if text.contains("qwen3-next") || text.contains("qwen3_next") {
        return 6;
    }
    if text.contains("qwen3") || architecture.starts_with("qwen3") {
        return 4;
    }
    if text.contains("qwen2.5") || text.contains("qwen2_5") {
        return 2;
    }
    0
}

/// `_quality_score`: a coarse prior from parameter count and family, adjusted
/// for the requested use case and the quant's quality penalty.
fn quality_score(model: &Value, quant: &str, use_case: &str) -> Score {
    let pb = params_b(model);
    let mut base: i64 = if pb < 1.0 {
        30
    } else if pb < 3.0 {
        45
    } else if pb < 7.0 {
        60
    } else if pb < 10.0 {
        75
    } else if pb < 20.0 {
        82
    } else if pb < 40.0 {
        89
    } else {
        95
    };

    let name = model_name(model).to_lowercase();
    if name.contains("qwen") {
        base += 2;
    }
    if name.contains("deepseek") {
        base += 3;
    }
    if name.contains("llama") {
        base += 2;
    }
    if name.contains("mistral") || name.contains("mixtral") {
        base += 1;
    }
    if name.contains("gemma") {
        base += 1;
    }

    base += architecture_bonus(model);
    // Every penalty in the table is a float, so Python's `base` becomes a float
    // here. A quant missing from the table adds the int 0 and stays an int.
    let mut score = match quant_value(QUANT_QUALITY_PENALTY, quant) {
        Some(penalty) => Score::Float(base as f64 + penalty),
        None => Score::Int(base),
    };

    let model_use_case = infer_use_case(model);
    if model_use_case == "coding" && use_case == "coding" {
        score = score.add(6);
    } else if model_use_case == "coding" && (use_case == "general" || use_case == "chat") {
        score = score.add(-10);
    }
    if model_use_case == "reasoning" && use_case == "reasoning" && pb >= 13.0 {
        score = score.add(5);
    } else if model_use_case == "reasoning" && use_case == "chat" {
        score = score.add(-4);
    }
    if model_use_case == "multimodal" && use_case == "multimodal" {
        score = score.add(6);
    }

    clamp_score(score)
}

/// Python `max(0, min(100, value))`, keeping the kind of the winning value.
fn clamp_score(score: Score) -> Score {
    let capped = if score.value() >= 100.0 {
        Score::Int(100)
    } else {
        score
    };
    if capped.value() <= 0.0 {
        Score::Int(0)
    } else {
        capped
    }
}

/// `_speed_score`: linear against the use case's target, capped at 100.
fn speed_score(tps: f64, use_case: &str) -> Score {
    let target = SPEED_TARGET
        .iter()
        .find(|(name, _)| *name == use_case)
        .map(|(_, target)| *target)
        .unwrap_or(40.0);
    clamp_score(Score::Float((tps / target) * 100.0))
}

/// `_fit_score`: reward a comfortable fit, penalize models that only just fit.
fn fit_score(required: f64, available: f64) -> Score {
    if required > available {
        return Score::Int(0);
    }
    if available <= 0.0 {
        return Score::Int(0);
    }
    let ratio = required / available;
    if ratio <= 0.5 {
        return Score::Float(60.0 + (ratio / 0.5) * 40.0);
    }
    if ratio <= 0.8 {
        return Score::Int(100);
    }
    if ratio <= 0.9 {
        return Score::Int(70);
    }
    Score::Int(50)
}

/// `_context_score`: full credit at the use case's context target.
fn context_score(ctx: f64, use_case: &str) -> Score {
    let target = CONTEXT_TARGET
        .iter()
        .find(|(name, _)| *name == use_case)
        .map(|(_, target)| *target)
        .unwrap_or(4096) as f64;
    if ctx >= target {
        Score::Int(100)
    } else if ctx >= target / 2.0 {
        Score::Int(70)
    } else {
        Score::Int(30)
    }
}

fn use_case_weights(use_case: &str) -> (f64, f64, f64, f64) {
    USE_CASE_WEIGHTS
        .iter()
        .find(|(name, _)| *name == use_case)
        .map(|(_, weights)| (weights[0], weights[1], weights[2], weights[3]))
        .unwrap_or((0.45, 0.30, 0.15, 0.10))
}

/// `_try_quant_at`: the first (run mode, quant, ctx, memory) that fits, halving
/// the context down to 1024 when the full context does not.
fn try_quant_at(
    model: &Value,
    quant: &str,
    ctx: Ctx,
    gpu_vram: f64,
    available_ram: f64,
) -> Option<(&'static str, String, Ctx, f64)> {
    let mut memory = estimate_memory_gb_f64(model, quant, ctx.as_f64());
    if gpu_vram > 0.0 && memory <= gpu_vram {
        return Some(("gpu", quant.to_string(), ctx, memory));
    }
    if gpu_vram > 0.0 && memory <= available_ram {
        return Some(("cpu_offload", quant.to_string(), ctx, memory));
    }
    if gpu_vram <= 0.0 && memory <= available_ram {
        return Some(("cpu_only", quant.to_string(), ctx, memory));
    }
    let mut cur_ctx = ctx.half();
    while cur_ctx.as_f64() >= 1024.0 {
        memory = estimate_memory_gb_f64(model, quant, cur_ctx.as_f64());
        if gpu_vram > 0.0 && memory <= gpu_vram {
            return Some(("gpu", quant.to_string(), cur_ctx, memory));
        }
        if memory <= available_ram {
            let run_mode = if gpu_vram > 0.0 {
                "cpu_offload"
            } else {
                "cpu_only"
            };
            return Some((run_mode, quant.to_string(), cur_ctx, memory));
        }
        cur_ctx = cur_ctx.half();
    }
    None
}

/// Leftmost match of `(?:…)(\d{1,2})` over `alternatives`, in Python's
/// alternation order, with the greedy two-digit preference.
///
/// Separator invariant: `_quant_bits` strips every `-`, `_` and space before it
/// calls this (`fit.py:247`), so the optional separator branch is dead there and
/// only `_native_quant`'s raw text relies on it ("gptq-4bit", "awq_8bit"). The
/// two callers must keep that split; do not strip separators before the
/// `_native_quant` calls, or "GPTQ-Int4" would stop being recognizable.
fn search_bit_width(text: &str, alternatives: &[&str]) -> Option<String> {
    for (position, _) in text.char_indices() {
        for alternative in alternatives {
            let Some(rest) = text[position..].strip_prefix(alternative) else {
                continue;
            };
            let rest = rest
                .strip_prefix('-')
                .or_else(|| rest.strip_prefix('_'))
                .unwrap_or(rest);
            let width: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .take(2)
                .collect();
            if !width.is_empty() {
                return Some(width);
            }
        }
    }
    None
}

/// `mlx[-_]?(\d{1,2})bit`: greedy two digits, then one.
fn search_mlx_bits(text: &str) -> Option<String> {
    for (position, _) in text.char_indices() {
        let Some(rest) = text[position..].strip_prefix("mlx") else {
            continue;
        };
        let rest = rest
            .strip_prefix('-')
            .or_else(|| rest.strip_prefix('_'))
            .unwrap_or(rest);
        for length in [2usize, 1] {
            let candidate: String = rest.chars().take(length).collect();
            if candidate.chars().count() == length
                && candidate.chars().all(|c| c.is_ascii_digit())
                && rest[candidate.len()..].starts_with("bit")
            {
                return Some(candidate);
            }
        }
    }
    None
}

/// `(\d{1,2})BIT`: leftmost one or two digits immediately before "BIT".
fn search_digits_before_bit(text: &str) -> Option<String> {
    for (position, character) in text.char_indices() {
        if !character.is_ascii_digit() {
            continue;
        }
        let rest = &text[position..];
        for length in [2usize, 1] {
            let candidate: String = rest.chars().take(length).collect();
            if candidate.chars().count() == length
                && candidate.chars().all(|c| c.is_ascii_digit())
                && rest[candidate.len()..].starts_with("BIT")
            {
                return Some(candidate);
            }
        }
    }
    None
}

/// `_quant_bits`: approximate bit width of a quant label, 0 when unknown.
///
/// The label is stripped of `-`, `_` and spaces first, exactly like
/// `fit.py:247`; that is what makes [`search_bit_width`]'s optional separator
/// dead on this path.
fn quant_bits(quant: &str) -> i64 {
    let upper = quant.to_uppercase().replace(['-', '_', ' '], "");
    if upper.starts_with("Q8")
        || upper.contains("FP8")
        || upper.contains("INT8")
        || upper.starts_with("W8")
    {
        return 8;
    }
    if upper.starts_with("Q4")
        || upper.starts_with("IQ4")
        || upper.contains("FP4")
        || upper.contains("NF4")
        || upper.contains("INT4")
        || upper.starts_with("W4")
    {
        return 4;
    }
    if upper.starts_with("Q2") || upper.starts_with("IQ2") {
        return 2;
    }
    if upper.starts_with("Q3") || upper.starts_with("IQ3") {
        return 3;
    }
    if upper.starts_with("Q5") {
        return 5;
    }
    if upper.starts_with("Q6") {
        return 6;
    }
    if upper.starts_with("F16") || upper.starts_with("BF16") || upper.starts_with("F32") {
        return 16;
    }
    // Prequantized formats: pull the bit-width digit (AWQ4 / GPTQ8 / 4BIT ...).
    if let Some(width) =
        search_bit_width(&upper, &["AWQ", "GPTQ", "MLX", "EXL2", "BNB", "INT", "W"])
            .or_else(|| search_digits_before_bit(&upper))
    {
        if let Ok(bits) = width.parse::<i64>() {
            if (2..=16).contains(&bits) {
                return bits;
            }
        }
    }
    0
}

/// `_native_quant`: the quant a repository actually ships, with canonical
/// catalog labels (`AWQ-4bit`, `GPTQ-Int8`, ...).
///
/// A missing or null `quantization` falls back to `Q4_K_M`; Python's `dict.get`
/// would hand back None for the null case and crash on `.startswith`, and no
/// catalog entry is shaped that way.
fn native_quant(model: &Value) -> String {
    let native = model
        .get("quantization")
        .and_then(Value::as_str)
        .unwrap_or("Q4_K_M")
        .to_string();
    let name = model_name(model).to_lowercase();
    let format = model
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let text = format!("{name} {format}");

    if text.contains("nvfp4") {
        return "NVFP4".to_string();
    }
    if has_bounded(&text, "fp8", Boundary::WithSpace) {
        return "FP8".to_string();
    }
    if text.contains("gptq") {
        return match search_bit_width(&text, &["gptq", "int", "w"]) {
            Some(width) => format!("GPTQ-Int{width}"),
            None => "GPTQ-Int4".to_string(),
        };
    }
    if text.contains("awq") {
        return match search_bit_width(&text, &["awq", "int", "w"]) {
            Some(width) => format!("AWQ-{width}bit"),
            None => "AWQ-4bit".to_string(),
        };
    }
    if text.contains("mlx") {
        return match search_mlx_bits(&text) {
            Some(width) => format!("mlx-{width}bit"),
            None => native,
        };
    }
    if !(truthy(model.get("is_gguf")) || truthy(model.get("gguf_sources")))
        && (has_bounded(&text, "8bit", Boundary::WithSpace)
            || has_bounded(&text, "int8bit", Boundary::WithSpace))
    {
        return "INT8".to_string();
    }
    native
}

fn is_letter(byte: u8) -> bool {
    byte.is_ascii_alphabetic()
}

fn is_digit(byte: u8) -> bool {
    byte.is_ascii_digit()
}

/// `_version_key`: the model's version number, used to break equal-score ties in
/// favor of the newer release. 0.0 when the name carries no version marker.
///
/// This is `[A-Za-z](\d+(?:\.\d+)?)(?![A-Za-z])` with Python's greedy
/// backtracking: a trailing letter makes the match give back digits, and a bare
/// integer of 100 or more is a parameter count, not a version, so the search
/// continues after it. ASCII digits only (the catalog names are ASCII).
pub fn version_key(name: &str) -> f64 {
    let bytes = name.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !is_letter(bytes[index]) {
            index += 1;
            continue;
        }
        let start = index + 1;
        if start >= bytes.len() || !is_digit(bytes[start]) {
            index += 1;
            continue;
        }
        let mut integer_end = start;
        while integer_end < bytes.len() && is_digit(bytes[integer_end]) {
            integer_end += 1;
        }
        let has_fraction = integer_end + 1 < bytes.len()
            && bytes[integer_end] == b'.'
            && is_digit(bytes[integer_end + 1]);
        let end = if has_fraction {
            let mut fraction_end = integer_end + 1;
            while fraction_end < bytes.len() && is_digit(bytes[fraction_end]) {
                fraction_end += 1;
            }
            if !is_letter(bytes.get(fraction_end).copied().unwrap_or(b' ')) {
                fraction_end
            } else if fraction_end - (integer_end + 1) > 1 {
                // Give back the last fraction digit: the next char is a digit.
                fraction_end - 1
            } else {
                // Drop the whole fraction group: the next char is '.'.
                integer_end
            }
        } else if !is_letter(bytes.get(integer_end).copied().unwrap_or(b' ')) {
            integer_end
        } else if integer_end - start >= 2 {
            // Give back one integer digit: the next char is a digit.
            integer_end - 1
        } else {
            // A lone digit followed by a letter is not a version marker.
            index += 1;
            continue;
        };
        let token = &name[start..end];
        let value = token.parse::<f64>().unwrap_or(0.0);
        if !token.contains('.') && value >= 100.0 {
            index = end;
            continue;
        }
        return value;
    }
    0.0
}

fn row_number(row: &Value, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn row_i64(row: &Value, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn row_text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Descending comparison that treats incomparable values as equal, matching
/// Python's float/string comparisons for the rows this module produces.
fn descending(left: f64, right: f64) -> Ordering {
    right.partial_cmp(&left).unwrap_or(Ordering::Equal)
}

/// `SORT_KEYS` plus `results.sort(..., reverse=True)`. Stable in both languages,
/// so rows with equal keys keep the order they were appended in.
///
/// An unknown sort key falls back to `"score"`, exactly like
/// `SORT_KEYS.get(sort, SORT_KEYS["score"])`.
pub fn sort_rows(rows: &mut [Value], sort: &str) {
    match sort {
        "speed" => rows.sort_by(|left, right| {
            descending(
                row_number(left, "speed_tps"),
                row_number(right, "speed_tps"),
            )
        }),
        "vram" => rows.sort_by(|left, right| {
            descending(
                row_number(left, "required_gb"),
                row_number(right, "required_gb"),
            )
        }),
        "params" => rows.sort_by(|left, right| {
            descending(row_number(left, "params_b"), row_number(right, "params_b"))
        }),
        "context" => {
            rows.sort_by_key(|row| std::cmp::Reverse(row_i64(row, "context")));
        }
        // Missing dates sort last: "" is below any date, and this sorts
        // descending for newest-first.
        "newest" => rows.sort_by(|left, right| {
            row_text(right, "release_date").cmp(row_text(left, "release_date"))
        }),
        // Score sort with the version-aware tiebreaker.
        _ => rows.sort_by(|left, right| {
            descending(row_number(left, "score"), row_number(right, "score")).then_with(|| {
                descending(
                    version_key(row_text(left, "name")),
                    version_key(row_text(right, "name")),
                )
            })
        }),
    }
}

/// `target_context or None` in the row: 0 is "no target context".
fn target_context_value(target_context: i64) -> Value {
    if target_context == 0 {
        Value::Null
    } else {
        Value::from(target_context)
    }
}

/// Score one catalog model against the detected hardware.
///
/// Returns None when the model cannot be scored at all (zero parameters, a
/// GGUF tier on a multi-GPU rig, a prequantized format the requested quant
/// excludes, or a fit that exceeds its budget). A model that fits nowhere still
/// produces a `too_tight` row so the client can show the truth.
pub fn analyze_model(
    model: &Value,
    system: &System,
    target_quant: Option<&str>,
    scoring_use_case: Option<&str>,
    target_context: Option<i64>,
) -> Option<Value> {
    let pb = params_b(model);
    if pb <= 0.0 {
        return None;
    }

    let target_quant = target_quant.filter(|quant| !quant.is_empty());
    let model_use_case = infer_use_case(model);
    let score_use_case = scoring_use_case
        .filter(|use_case| !use_case.is_empty())
        .unwrap_or("general");
    let has_gpu = truthy(system.get("has_gpu"));
    let gpu_vram = if has_gpu {
        system_number(system, "gpu_vram_gb")
    } else {
        0.0
    };
    let gpu_count = match system.get("gpu_count").and_then(Value::as_f64) {
        Some(count) if count != 0.0 => count,
        _ => 1.0,
    };
    let single_gpu_vram = if gpu_count > 1.0 {
        gpu_vram / gpu_count
    } else {
        gpu_vram
    };
    let available_ram = system_number(system, "available_ram_gb");
    // A user-picked GPU config wants rows that run ON the GPU(s), so the
    // offload budget is zeroed (fit.py:311-317).
    let gpu_only = truthy(system.get("gpu_only")) && has_gpu && gpu_vram > 0.0;
    let effective_ram = if gpu_only { 0.0 } else { available_ram };
    let is_moe = model.get("is_moe").cloned().unwrap_or(Value::Bool(false));
    // `model.get("context_length", 4096) or 4096`: the catalog number keeps its
    // JSON kind, so a float context stays a float into min(), the memory
    // estimate and the emitted row.
    let model_ctx = match model.get("context_length") {
        Some(Value::Number(number)) if number.as_f64().is_some_and(|value| value != 0.0) => {
            match number.as_i64() {
                Some(value) => Ctx::Int(value),
                None => Ctx::Float(number.as_f64().unwrap_or(4096.0)),
            }
        }
        _ => Ctx::Int(4096),
    };
    let target_context = target_context.unwrap_or(0);
    // Python min(model_ctx, target_context) returns the target only when it is
    // strictly smaller; a tie keeps the model's own kind.
    let ctx = if target_context > 0 && (target_context as f64) < model_ctx.as_f64() {
        Ctx::Int(target_context)
    } else {
        model_ctx
    };

    let native_quant = native_quant(model);
    let prequantized = is_prequantized(model);

    // llama.cpp cannot shard GGUF across GPUs, so GGUF/dense builds see one
    // GPU's VRAM; prequantized AWQ/GPTQ/FP8 builds are served sharded by vLLM
    // and get the full multi-GPU VRAM.
    let is_gguf = truthy(model.get("gguf_sources"));
    let native_quant_upper = native_quant.to_uppercase();
    let is_gguf_quant = GGUF_QUANT_PREFIXES
        .iter()
        .any(|prefix| native_quant_upper.starts_with(prefix));
    let effective_vram = if (is_gguf || is_gguf_quant) && !prequantized {
        single_gpu_vram
    } else {
        gpu_vram
    };
    let native_gpu_only = prequantized && !native_quant.starts_with("mlx-");

    let quant_to_try = if prequantized {
        // Native HF/vLLM repos come at a fixed format; a GGUF tier selection
        // does not treat same-bit AWQ/GPTQ builds as equivalent.
        if let Some(target) = target_quant {
            if !NATIVE_QUANT_PREFIXES
                .iter()
                .any(|prefix| target.starts_with(prefix))
            {
                return None;
            }
            let target_bits = quant_bits(target);
            let native_bits = quant_bits(&native_quant);
            if target_bits != 0 && native_bits != 0 && target_bits != native_bits {
                return None;
            }
        }
        native_quant.clone()
    } else if let Some(target) = target_quant {
        target.to_string()
    } else if gpu_count >= 2.0 {
        // vLLM/SGLang cannot serve GGUF Q* quants, so a multi-GPU rig defaults
        // non-prequantized models to BF16.
        "BF16".to_string()
    } else {
        "Q4_K_M".to_string()
    };

    if gpu_count >= 2.0 {
        let upper = quant_to_try.to_uppercase();
        if MULTI_GPU_QUANT_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        {
            return None;
        }
    }

    let offload_budget = if native_gpu_only { 0.0 } else { effective_ram };
    let Some((run_mode, quant, fit_ctx, required_gb)) =
        try_quant_at(model, &quant_to_try, ctx, effective_vram, offload_budget)
    else {
        // Surface the model with a "too_tight" badge instead of dropping it.
        let oversized_required = estimate_memory_gb_f64(model, &quant_to_try, ctx.as_f64());
        let mut row = Map::new();
        row.insert(
            "name".to_string(),
            model.get("name").cloned().unwrap_or(Value::Null),
        );
        row.insert(
            "provider".to_string(),
            model.get("provider").cloned().unwrap_or(Value::Null),
        );
        row.insert(
            "parameter_count".to_string(),
            model.get("parameter_count").cloned().unwrap_or(Value::Null),
        );
        row.insert("params_b".to_string(), Value::from(py_round(pb, 1)));
        row.insert("is_moe".to_string(), is_moe);
        row.insert("use_case".to_string(), Value::from(model_use_case));
        row.insert("fit_level".to_string(), Value::from("too_tight"));
        row.insert("run_mode".to_string(), Value::from("no_fit"));
        row.insert("quant".to_string(), Value::from(quant_to_try));
        row.insert("context".to_string(), ctx.to_value());
        row.insert(
            "required_gb".to_string(),
            Value::from(py_round(oversized_required, 1)),
        );
        row.insert("speed_tps".to_string(), Value::from(0i64));
        row.insert("score".to_string(), Value::from(0i64));
        let mut scores = Map::new();
        scores.insert("quality".to_string(), Value::from(0i64));
        scores.insert("speed".to_string(), Value::from(0i64));
        scores.insert("fit".to_string(), Value::from(0i64));
        scores.insert("context".to_string(), Value::from(0i64));
        row.insert("scores".to_string(), Value::Object(scores));
        row.insert(
            "gguf_sources".to_string(),
            model
                .get("gguf_sources")
                .cloned()
                .unwrap_or_else(empty_array),
        );
        row.insert("context_length".to_string(), model_ctx.to_value());
        row.insert(
            "target_context".to_string(),
            target_context_value(target_context),
        );
        return Some(Value::Object(row));
    };

    // The requested column's budget: VRAM for a GPU row, system RAM otherwise.
    let budget = if run_mode == "gpu" {
        effective_vram
    } else {
        available_ram
    };
    if required_gb > budget {
        return None;
    }
    let fit_level = if run_mode == "gpu" {
        let recommended = model
            .get("recommended_ram_gb")
            .and_then(Value::as_f64)
            .filter(|value| *value != 0.0)
            .unwrap_or(required_gb);
        if recommended <= gpu_vram {
            "perfect"
        } else if gpu_vram >= required_gb * 1.2 {
            "good"
        } else {
            "marginal"
        }
    } else if run_mode == "cpu_offload" {
        if available_ram >= required_gb * 1.2 {
            "good"
        } else {
            "marginal"
        }
    } else {
        "marginal"
    };

    // Fraction of the model that spills to CPU RAM, which drives the offload
    // speed model.
    let offload_frac = if run_mode == "cpu_offload" && required_gb > 0.0 && effective_vram > 0.0 {
        f64::max(0.0, (required_gb - effective_vram) / required_gb)
    } else {
        0.0
    };
    let tps = estimate_speed(model, &quant, run_mode, system, offload_frac);

    let quality = quality_score(model, &quant, score_use_case);
    let speed = speed_score(tps, score_use_case);
    let fit = fit_score(required_gb, budget);
    let context = context_score(fit_ctx.as_f64(), score_use_case);

    let (weight_quality, weight_speed, weight_fit, weight_context) =
        use_case_weights(score_use_case);
    let composite = quality.value() * weight_quality
        + speed.value() * weight_speed
        + fit.value() * weight_fit
        + context.value() * weight_context;

    let mut scores = Map::new();
    scores.insert("quality".to_string(), quality.rounded(1).to_value());
    scores.insert("speed".to_string(), speed.rounded(1).to_value());
    scores.insert("fit".to_string(), fit.rounded(1).to_value());
    scores.insert("context".to_string(), context.rounded(1).to_value());

    let mut row = Map::new();
    row.insert(
        "name".to_string(),
        model.get("name").cloned().unwrap_or(Value::Null),
    );
    row.insert(
        "provider".to_string(),
        model.get("provider").cloned().unwrap_or(Value::Null),
    );
    row.insert(
        "parameter_count".to_string(),
        model.get("parameter_count").cloned().unwrap_or(Value::Null),
    );
    row.insert("params_b".to_string(), Value::from(py_round(pb, 1)));
    row.insert("is_moe".to_string(), is_moe);
    row.insert("use_case".to_string(), Value::from(model_use_case));
    row.insert("fit_level".to_string(), Value::from(fit_level));
    row.insert("run_mode".to_string(), Value::from(run_mode));
    row.insert("quant".to_string(), Value::from(quant));
    row.insert("context".to_string(), fit_ctx.to_value());
    row.insert(
        "required_gb".to_string(),
        Value::from(py_round(required_gb, 1)),
    );
    row.insert("speed_tps".to_string(), Value::from(py_round(tps, 1)));
    row.insert("score".to_string(), Value::from(py_round(composite, 1)));
    row.insert("scores".to_string(), Value::Object(scores));
    row.insert(
        "gguf_sources".to_string(),
        model
            .get("gguf_sources")
            .cloned()
            .unwrap_or_else(empty_array),
    );
    row.insert("context_length".to_string(), model_ctx.to_value());
    row.insert(
        "release_date".to_string(),
        model
            .get("release_date")
            .cloned()
            .unwrap_or_else(|| Value::from("")),
    );
    row.insert(
        "target_context".to_string(),
        target_context_value(target_context),
    );
    Some(Value::Object(row))
}

fn empty_array() -> Value {
    Value::Array(Vec::new())
}

/// Rank the catalog against the detected hardware, exactly like `rank_models`.
pub fn rank_models(system: &System, options: &RankOptions) -> Vec<Value> {
    let use_case = options
        .use_case
        .as_deref()
        .filter(|use_case| !use_case.is_empty());
    let quant = options.quant.as_deref().filter(|quant| !quant.is_empty());
    let search = options
        .search
        .as_deref()
        .filter(|search| !search.is_empty());

    // Image-generation models live in `services.hwfit.image_models`, which does
    // not exist in this tree: Python's guarded import fails, `rank_image_models`
    // is None and the branch returns an empty list before the main path runs
    // (fit.py:533-568). Mirror that literally.
    if use_case == Some("image_gen") {
        return Vec::new();
    }

    let filter_native = quant.is_some_and(|quant| {
        NATIVE_QUANT_PREFIXES
            .iter()
            .any(|prefix| quant.starts_with(prefix))
    });

    let backend = system
        .get("backend")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    // "mps" is accepted here, but nowhere else: _estimate_speed still reads the
    // literal backend and gives it the 70 fallback.
    let apple_silicon = matches!(backend.as_str(), "mps" | "metal" | "apple");
    let rocm = backend == "rocm";
    let gpu_family = system
        .get("gpu_family")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let consumer_amd = rocm && gpu_family == "rdna";

    let mut results: Vec<Value> = Vec::new();
    for model in catalog() {
        let native = native_quant(model);

        // MLX needs the mlx_lm runtime, which no serve command targets.
        if native.starts_with("mlx-") || model_name(model).to_lowercase().contains("mlx") {
            continue;
        }

        // ROCm AWQ/GPTQ/FP8 support is too brittle to recommend by default;
        // they stay discoverable through the explicit quant filter.
        if rocm && is_prequantized(model) && !filter_native {
            continue;
        }

        // Apple Silicon and consumer RDNA serve through llama.cpp/Ollama, which
        // are GGUF-only, so anything without a real GGUF is not servable.
        if (apple_silicon || consumer_amd)
            && !(truthy(model.get("is_gguf")) || truthy(model.get("gguf_sources")))
        {
            continue;
        }

        if filter_native {
            let quant = quant.unwrap_or("");
            if quant == "FP8" && native != "FP8" {
                continue;
            }
            if quant == "FP4" && !matches!(native.as_str(), "FP4" | "NVFP4" | "MXFP4" | "NF4") {
                continue;
            }
            if quant.starts_with("AWQ") && !native.starts_with("AWQ") {
                continue;
            }
            if quant.starts_with("GPTQ") && !native.starts_with("GPTQ") {
                continue;
            }
            if quant.starts_with("NVFP4") && !native.starts_with("NVFP4") {
                continue;
            }
            if matches!(quant, "INT4" | "INT8" | "W4A16" | "W8A8" | "W8A16") && native != quant {
                continue;
            }
        }

        if let Some(search) = search {
            let needle = search.to_lowercase();
            let name = model_name(model).to_lowercase();
            let provider = model
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            if !name.contains(&needle) && !provider.contains(&needle) {
                continue;
            }
        }

        let result = analyze_model(
            model,
            system,
            quant,
            Some(use_case.unwrap_or("general")),
            options.target_context,
        );
        let Some(result) = result else {
            continue;
        };

        if use_case
            .is_some_and(|use_case| use_case != infer_use_case(model) && use_case != "general")
        {
            continue;
        }

        results.push(result);
    }

    if options.fit_only {
        results.retain(|row| row.get("fit_level").and_then(Value::as_str) != Some("too_tight"));
    }
    sort_rows(&mut results, &options.sort);
    results.truncate(options.limit);
    results
}

#[cfg(test)]
mod tests {
    use super::version_key;

    #[test]
    fn version_key_reads_the_first_marker() {
        assert_eq!(version_key("M2"), 2.0);
        assert_eq!(version_key("MiniMax-M2.7"), 2.7);
        assert_eq!(version_key("a1.5B"), 1.0);
        assert_eq!(version_key("a12.3B"), 12.0);
        assert_eq!(version_key("a123B"), 12.0);
        assert_eq!(version_key("M2B"), 0.0);
    }
}
