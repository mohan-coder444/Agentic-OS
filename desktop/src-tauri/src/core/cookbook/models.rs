// Model catalog and per-model helpers, ported value for value from
// `backend/services/cookbook/hwfit/models.py` (Stage 4). The catalog is the
// Python file copied byte for byte into `resources/cookbook/hf_models.json`,
// embedded so the shipped app needs no Python tree or network refresh.

use std::sync::OnceLock;

use serde_json::{Map, Value};

/// Quality order used when searching for a quant that fits a budget.
pub const QUANT_HIERARCHY: &[&str] = &["Q8_0", "Q6_K", "Q5_K_M", "Q4_K_M", "Q3_K_M", "Q2_K"];

/// Effective bytes per parameter, by quant. `FP4-MoE-Mixed` is the
/// DeepSeek-V4-style mix: experts in FP4, dense/attention in FP8, embeddings in
/// BF16, which lands near 0.55 B/param by weight count.
pub const QUANT_BPP: &[(&str, f64)] = &[
    ("F32", 4.0),
    ("F16", 2.0),
    ("BF16", 2.0),
    ("FP8", 1.0),
    ("FP4", 0.50),
    ("NVFP4", 0.50),
    ("MXFP4", 0.50),
    ("NF4", 0.50),
    ("INT4", 0.50),
    ("INT8", 1.0),
    ("W4A16", 0.50),
    ("W8A8", 1.0),
    ("W8A16", 1.0),
    ("Q8_0", 1.05),
    ("Q6_K", 0.80),
    ("Q5_K_M", 0.68),
    ("Q4_K_M", 0.58),
    ("Q4_0", 0.58),
    ("Q3_K_M", 0.48),
    ("Q2_K", 0.37),
    ("AWQ-4bit", 0.50),
    ("AWQ-8bit", 1.0),
    ("GPTQ-Int4", 0.50),
    ("GPTQ-Int8", 1.0),
    ("mlx-4bit", 0.55),
    ("mlx-8bit", 1.0),
    ("mlx-6bit", 0.75),
    ("FP4-MoE-Mixed", 0.55),
    ("FP8-Mixed", 1.0),
];

/// Relative decode speed multiplier, by quant.
pub const QUANT_SPEED_MULT: &[(&str, f64)] = &[
    ("F16", 0.6),
    ("BF16", 0.6),
    ("FP8", 0.85),
    ("FP4", 1.15),
    ("NVFP4", 1.15),
    ("MXFP4", 1.15),
    ("NF4", 1.10),
    ("INT4", 1.15),
    ("INT8", 0.85),
    ("W4A16", 1.15),
    ("W8A8", 0.85),
    ("W8A16", 0.85),
    ("Q8_0", 0.8),
    ("Q6_K", 0.95),
    ("Q5_K_M", 1.0),
    ("Q4_K_M", 1.15),
    ("Q4_0", 1.15),
    ("Q3_K_M", 1.25),
    ("Q2_K", 1.35),
    ("AWQ-4bit", 1.2),
    ("AWQ-8bit", 0.85),
    ("GPTQ-Int4", 1.2),
    ("GPTQ-Int8", 0.85),
    ("mlx-4bit", 1.15),
    ("mlx-8bit", 0.85),
    ("mlx-6bit", 1.0),
    // Slightly slower than pure FP4 because of mixed-dtype dispatch.
    ("FP4-MoE-Mixed", 1.10),
    ("FP8-Mixed", 0.85),
];

/// Quality penalty in score points, by quant. Plain `AWQ`/`GPTQ` are calibrated
/// reconstructions, not raw 8-bit weights, so they lose a little against FP8.
pub const QUANT_QUALITY_PENALTY: &[(&str, f64)] = &[
    ("F16", 0.0),
    ("BF16", 0.0),
    ("FP8", 0.0),
    ("FP4", -3.0),
    ("NVFP4", -3.0),
    ("MXFP4", -3.0),
    ("NF4", -4.0),
    ("INT4", -4.0),
    ("INT8", 0.0),
    ("W4A16", -4.0),
    ("W8A8", 0.0),
    ("W8A16", 0.0),
    ("Q8_0", 0.0),
    ("Q6_K", -1.0),
    ("Q5_K_M", -2.0),
    ("Q4_K_M", -5.0),
    ("Q4_0", -5.0),
    ("Q3_K_M", -8.0),
    ("Q2_K", -12.0),
    ("AWQ", -1.0),
    ("AWQ-4bit", -4.0),
    ("AWQ-8bit", -1.0),
    ("GPTQ", -1.0),
    ("GPTQ-Int4", -4.0),
    ("GPTQ-Int8", -1.0),
    ("mlx-4bit", -4.0),
    ("mlx-8bit", -0.5),
    ("mlx-6bit", -1.5),
    // Only the MoE experts are FP4; activation-sensitive layers stay high
    // precision, so realized quality sits close to FP8.
    ("FP4-MoE-Mixed", -0.5),
    ("FP8-Mixed", 0.0),
];

/// Exact bytes per parameter for the quant hierarchy, by quant.
pub const QUANT_BYTES_PER_PARAM: &[(&str, f64)] = &[
    ("F16", 2.0),
    ("BF16", 2.0),
    ("FP8", 1.0),
    ("FP4", 0.5),
    ("NVFP4", 0.5),
    ("MXFP4", 0.5),
    ("NF4", 0.5),
    ("INT4", 0.5),
    ("INT8", 1.0),
    ("W4A16", 0.5),
    ("W8A8", 1.0),
    ("W8A16", 1.0),
    ("Q8_0", 1.0),
    ("Q6_K", 0.75),
    ("Q5_K_M", 0.625),
    ("Q4_K_M", 0.5),
    ("Q4_0", 0.5),
    ("Q3_K_M", 0.375),
    ("Q2_K", 0.25),
    ("AWQ-4bit", 0.5),
    ("AWQ-8bit", 1.0),
    ("GPTQ-Int4", 0.5),
    ("GPTQ-Int8", 1.0),
    ("mlx-4bit", 0.5),
    ("mlx-8bit", 1.0),
    ("mlx-6bit", 0.75),
    ("FP4-MoE-Mixed", 0.55),
    ("FP8-Mixed", 1.0),
];

/// Pre-quantized formats that must not go through the GGUF quant hierarchy.
/// These are native HF/vLLM-style repos, not llama.cpp GGUF tiers.
const PREQUANTIZED_PREFIXES: &[&str] = &[
    "AWQ-",
    "GPTQ-",
    "mlx-",
    "FP8",
    "FP4",
    "NVFP4",
    "MXFP4",
    "NF4",
    "INT4",
    "INT8",
    "W4A16",
    "W8A8",
    "W8A16",
    "FP4-MoE-Mixed",
    "FP8-Mixed",
];

const CATALOG_JSON: &str = include_str!("../../../resources/cookbook/hf_models.json");

static CATALOG: OnceLock<Vec<Value>> = OnceLock::new();

/// The normalized catalog embedded in the binary. Parsed once; a corrupt
/// embedded catalog yields an empty slice (the route reports "model catalog
/// missing") instead of panicking in production.
pub fn catalog() -> &'static [Value] {
    CATALOG.get_or_init(|| match serde_json::from_str::<Value>(CATALOG_JSON) {
        Ok(Value::Array(entries)) => entries.into_iter().map(normalize_model_entry).collect(),
        _ => Vec::new(),
    })
}

/// Look up a value in one of the quant tables.
pub fn quant_value(table: &[(&str, f64)], quant: &str) -> Option<f64> {
    table
        .iter()
        .find(|(name, _)| *name == quant)
        .map(|(_, value)| *value)
}

/// Python's `round()` for a float. For `ndigits >= 0` this matches CPython's
/// round-half-to-even on the exact binary value (verified over tens of
/// thousands of cases), so `round(2.675, 2) == 2.67` and `round(0.5) == 0.0`.
/// Negative digits use a power-of-ten scaling approximation that can differ
/// from CPython for large magnitudes; no call site uses negative digits.
pub fn py_round(x: f64, ndigits: i32) -> f64 {
    if ndigits >= 0 {
        // Fixed-precision formatting is correctly rounded on the exact value,
        // the same decimal rounding CPython applies before parsing back.
        let text = format!("{:.*}", ndigits as usize, x);
        return text.parse::<f64>().unwrap_or(x);
    }
    // Python rounds exactly here too; scaling by a power of ten is the closest
    // dependency-free equivalent and matches for the one-decimal call sites.
    let exponent = ndigits.saturating_neg().clamp(0, 308);
    let scale = 10f64.powi(exponent);
    (x / scale).round_ties_even() * scale
}

/// Total parameters in billions, from the raw count when present and otherwise
/// from the human-readable `parameter_count` ("7B", "355M", "80K", "1T").
pub fn params_b(model: &Value) -> f64 {
    if let Some(raw) = model.get("parameters_raw").and_then(Value::as_f64) {
        if raw > 0.0 {
            return raw / 1_000_000_000.0;
        }
    }

    let pc = model
        .get("parameter_count")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !pc.is_empty() {
        if let Some((value, suffix)) = parse_parameter_count(pc) {
            return match suffix {
                Some('B') => value,
                Some('M') => value / 1000.0,
                Some('K') => value / 1_000_000.0,
                Some('T') => value * 1000.0,
                // No unit (or the unused "G" suffix): a bare number below a
                // million is conventionally a millions count ("355" = 355M),
                // while a very large bare value is a raw parameter count.
                _ => {
                    if value >= 1_000_000.0 {
                        value / 1_000_000_000.0
                    } else {
                        value / 1000.0
                    }
                }
            };
        }
    }
    0.0
}

/// Active parameters in billions. For MoE only the active experts have KV state
/// and affect speed; total parameters still drive VRAM.
pub fn active_params_b(model: &Value) -> f64 {
    if truthy(model.get("is_moe")) {
        if let Some(active) = model.get("active_parameters").and_then(Value::as_f64) {
            if active != 0.0 {
                return active / 1_000_000_000.0;
            }
        }
    }
    params_b(model)
}

/// Estimated VRAM in GiB. All weights are loaded even for MoE; the KV cache
/// scales with active parameters and context length.
pub fn estimate_memory_gb(model: &Value, quant: &str, ctx: i64) -> f64 {
    estimate_memory_gb_f64(model, quant, ctx as f64)
}

/// [`estimate_memory_gb`] with a context length Python may hold as a float
/// (`model.get("context_length")` is whatever number the catalog carries).
/// `models.py:184` multiplies that number in as-is, so an int and its exact
/// float produce the same f64 here; the name keeps that reachability explicit.
pub fn estimate_memory_gb_f64(model: &Value, quant: &str, ctx: f64) -> f64 {
    let pb = params_b(model);
    let bpp = quant_value(QUANT_BPP, quant).unwrap_or(0.58);
    let kv_params = active_params_b(model);
    pb * bpp + 0.000008 * kv_params * ctx + 0.5
}

/// Best quant that fits `budget_gb`, halving the context down to 1024 when the
/// full context does not fit. Pre-quantized models keep their native quant.
///
/// Returns only the quant: Python also returned the possibly halved context
/// and the memory estimate, so a caller that needs those must recompute them.
/// A null `quantization` maps to the Q4_K_M default here where Python's
/// `dict.get` yields None; both fall back to the same 0.58 BPP, and no Python
/// caller reaches that shape today.
pub fn best_quant_for_budget(model: &Value, budget_gb: f64, ctx: i64) -> Option<String> {
    if is_prequantized(model) {
        let quant = model
            .get("quantization")
            .and_then(Value::as_str)
            .unwrap_or("Q4_K_M");
        if estimate_memory_gb(model, quant, ctx) <= budget_gb {
            return Some(quant.to_string());
        }
        let mut cur_ctx = ctx / 2;
        while cur_ctx >= 1024 {
            if estimate_memory_gb(model, quant, cur_ctx) <= budget_gb {
                return Some(quant.to_string());
            }
            cur_ctx /= 2;
        }
        return None;
    }

    // GGUF: best quality first, then fall back.
    for q in QUANT_HIERARCHY {
        if estimate_memory_gb(model, q, ctx) <= budget_gb {
            return Some((*q).to_string());
        }
    }

    let mut cur_ctx = ctx / 2;
    while cur_ctx >= 1024 {
        for q in QUANT_HIERARCHY {
            if estimate_memory_gb(model, q, cur_ctx) <= budget_gb {
                return Some((*q).to_string());
            }
        }
        cur_ctx /= 2;
    }
    None
}

/// Coarse use-case label from the model name and its catalog `use_case` text.
pub fn infer_use_case(model: &Value) -> &'static str {
    let name = model
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let use_case = model
        .get("use_case")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let combined = format!("{name} {use_case}");

    if ["embedding", "embed", "bge"]
        .iter()
        .any(|key| combined.contains(key))
    {
        return "embedding";
    }
    if [
        "tts",
        "text-to-speech",
        "speech-synthesis",
        "cosyvoice",
        "parler",
    ]
    .iter()
    .any(|key| combined.contains(key))
    {
        return "tts";
    }
    if ["stt", "speech-to-text", "whisper", "transcri", "asr"]
        .iter()
        .any(|key| combined.contains(key))
    {
        return "stt";
    }
    if combined.contains("code") {
        return "coding";
    }
    if ["vision", "multimodal", "vlm", "vl-"]
        .iter()
        .any(|key| combined.contains(key))
    {
        return "multimodal";
    }
    if ["reason", "chain-of-thought", "deepseek-r1"]
        .iter()
        .any(|key| combined.contains(key))
    {
        return "reasoning";
    }
    if ["chat", "instruction"]
        .iter()
        .any(|key| combined.contains(key))
    {
        return "chat";
    }
    "general"
}

/// True for native pre-quantized formats (AWQ/GPTQ/MLX/FP8/FP4/INT8...) that
/// must not be reassigned a GGUF quant tier.
pub fn is_prequantized(model: &Value) -> bool {
    let quant = model
        .get("quantization")
        .and_then(Value::as_str)
        .unwrap_or("");
    let name = model
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let format = model
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let text = format!("{name} {format}");
    let is_gguf = truthy(model.get("is_gguf")) || truthy(model.get("gguf_sources"));

    text.contains("nvfp4")
        || has_bounded(&text, "fp8", Boundary::WithSpace)
        || (!is_gguf
            && (has_bounded(&text, "8bit", Boundary::WithSpace)
                || has_bounded(&text, "int8bit", Boundary::WithSpace)))
        || ["awq", "gptq", "mlx"]
            .iter()
            .any(|marker| text.contains(marker))
        || PREQUANTIZED_PREFIXES
            .iter()
            .any(|prefix| quant.starts_with(prefix))
}

/// `_normalize_model_entry`: a name that carries a quant marker fills in a
/// missing or placeholder quantization, or overrides it for discovered rows.
fn normalize_model_entry(mut model: Value) -> Value {
    let Some(object) = model.as_object_mut() else {
        return model;
    };
    let name = string_field(object, "name");
    let inferred = infer_quantization_from_name(&name);
    if inferred.is_empty() {
        return model;
    }
    let placeholder = match object.get("quantization") {
        None | Some(Value::Null) => true,
        Some(Value::String(value)) => value.is_empty() || value == "Q4_K_M",
        Some(_) => false,
    };
    if placeholder || truthy(object.get("_discovered")) {
        object.insert(
            "quantization".to_string(),
            Value::String(inferred.to_string()),
        );
    }
    model
}

/// `infer_quantization_from_name`, including the check order (NVFP4/MXFP4
/// before the bounded tokens, `is8` before the family checks).
pub fn infer_quantization_from_name(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("nvfp4") {
        return "NVFP4";
    }
    if n.contains("mxfp4") {
        return "MXFP4";
    }
    if has_bounded(&n, "nf4", Boundary::Strict) {
        return "NF4";
    }
    if has_bounded(&n, "fp4", Boundary::Strict) {
        return "FP4";
    }
    if has_bounded(&n, "w4a16", Boundary::Strict) {
        return "W4A16";
    }
    if has_bounded(&n, "w8a8", Boundary::Strict) {
        return "W8A8";
    }
    if has_bounded(&n, "w8a16", Boundary::Strict) {
        return "W8A16";
    }
    let is8 = n.contains("8bit") || n.contains("8-bit") || n.contains("int8");
    if n.contains("awq") {
        return if is8 { "AWQ-8bit" } else { "AWQ-4bit" };
    }
    if n.contains("gptq") {
        return if is8 { "GPTQ-Int8" } else { "GPTQ-Int4" };
    }
    if n.contains("mlx") {
        if n.contains("6bit") {
            return "mlx-6bit";
        }
        return if is8 { "mlx-8bit" } else { "mlx-4bit" };
    }
    if n.contains("fp8") {
        return "FP8";
    }
    if n.contains("int4") || n.contains("4bit") || n.contains("4-bit") {
        return "INT4";
    }
    if n.contains("int8") || n.contains("8bit") || n.contains("8-bit") {
        return "INT8";
    }
    ""
}

/// Boundary rules for Python `re` token matches. Python uses two classes:
/// quantization inference (`models.py:86-95`) accepts only `-`, `_`, `/`, start
/// and end, while the prequantized checks (`models.py:130-131`) also accept
/// whitespace on the trailing side.
#[derive(Clone, Copy)]
pub(crate) enum Boundary {
    Strict,
    WithSpace,
}

/// Python `re` token match: `(^|[-_/])token($|[-_/])` for [`Boundary::Strict`],
/// with `\s` added to the trailing class for [`Boundary::WithSpace`].
pub(crate) fn has_bounded(text: &str, token: &str, boundary: Boundary) -> bool {
    let mut from = 0;
    while let Some(pos) = text[from..].find(token) {
        let start = from + pos;
        let end = start + token.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| matches!(c, '-' | '_' | '/'));
        let after_ok = match boundary {
            Boundary::Strict => text[end..]
                .chars()
                .next()
                .is_none_or(|c| matches!(c, '-' | '_' | '/')),
            Boundary::WithSpace => text[end..]
                .chars()
                .next()
                .is_none_or(|c| c == '-' || c == '_' || c == '/' || c.is_whitespace()),
        };
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Python truthiness for the JSON values these helpers test.
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn string_field(object: &Map<String, Value>, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `^([\d.]+)\s*([BKMGT]?)$` on the stripped, upper-cased count. A group that
/// does not parse as a float ("1.5.3B") is an unknown size, i.e. no match.
fn parse_parameter_count(text: &str) -> Option<(f64, Option<char>)> {
    let text = text.trim().to_uppercase();
    let digits: String = text
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    let rest = text[digits.len()..].trim_start();
    let mut chars = rest.chars();
    let suffix = match chars.next() {
        None => None,
        Some(c @ ('B' | 'K' | 'M' | 'G' | 'T')) => Some(c),
        Some(_) => return None,
    };
    if chars.next().is_some() {
        return None;
    }
    let value = digits.parse::<f64>().ok()?;
    Some((value, suffix))
}
