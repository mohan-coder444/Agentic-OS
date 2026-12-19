// Catalog and model helpers ported from backend/services/cookbook/hwfit/models.py.
//
// The oracle in rust/stage4/oracle/helpers.json was captured from the unchanged
// Python scorer (task 1). Values are compared as parsed numbers: exact f64 bit
// equality for params_b / active_params_b, and serialized text for memory
// estimates (all are plain decimals; task 1 bans exponent floats in the oracle).
// Text comparison would be wrong for params_b: Python prints 8.0074e-05 where
// serde_json prints 8.0074e-5 for the two tiny catalog entries.

use std::fs;
use std::path::Path;

use nexus_desktop::core::cookbook::models::{
    active_params_b, catalog, estimate_memory_gb, infer_quantization_from_name, infer_use_case,
    is_prequantized, params_b, py_round,
};
use serde_json::Value;

const ORACLE: &str = include_str!("../../../rust/stage4/oracle/helpers.json");

// Captured with `python -B` from `hwfit.models.get_models()` on the unchanged
// Python tree (no files written). The empty quantization value is included.
const PYTHON_QUANTIZATION_COUNTS: &[(&str, usize)] = &[
    ("AWQ-4bit", 237),
    ("AWQ-8bit", 116),
    ("BF16", 7),
    ("F16", 1),
    ("FP4-MoE-Mixed", 2),
    ("FP8", 49),
    ("FP8-Mixed", 2),
    ("GPTQ-Int4", 12),
    ("GPTQ-Int8", 5),
    ("INT4", 1),
    ("INT8", 1),
    ("MXFP4", 1),
    ("NVFP4", 11),
    ("Q4_K_M", 393),
    ("mlx-4bit", 32),
    ("mlx-6bit", 13),
    ("mlx-8bit", 28),
];

fn repo_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn assert_float_bits(actual: f64, expected: &Value, label: &str) {
    let number = expected
        .as_number()
        .unwrap_or_else(|| panic!("{label}: oracle value is not a number"));
    assert!(
        number.is_f64(),
        "{label}: oracle value {expected} is an int, not a float"
    );
    let want = number.as_f64().unwrap();
    assert_eq!(
        actual.to_bits(),
        want.to_bits(),
        "{label}: got {actual:?}, want {want:?}"
    );
}

#[test]
fn catalog_copy_is_byte_identical_to_python_catalog() {
    // Stage 5 deletes this test together with the Python tree.
    let shipped =
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/cookbook/hf_models.json"))
            .expect("shipped catalog");
    let python = fs::read(repo_root().join("backend/services/cookbook/hwfit/data/hf_models.json"))
        .expect("python catalog");
    assert_eq!(shipped, python);
}

#[test]
fn catalog_has_911_entries() {
    let entries = catalog();
    assert_eq!(entries.len(), 911);
    assert_eq!(
        entries[0]["name"].as_str(),
        Some("echarlaix/tiny-random-PhiForCausalLM")
    );
    // Normalization ran on the embedded copy.
    let normalized = entries
        .iter()
        .filter(|m| m["quantization"] == "MXFP4")
        .count();
    assert!(normalized > 0);
}

#[test]
fn third_party_notice_copy_is_identical() {
    let shipped = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/cookbook/THIRD_PARTY_NOTICES.md"),
    )
    .expect("shipped notice");
    let python = fs::read(repo_root().join("backend/services/cookbook/THIRD_PARTY_NOTICES.md"))
        .expect("python notice");
    assert_eq!(shipped, python);
    assert!(String::from_utf8_lossy(&shipped).contains("llmfit"));
}

#[test]
fn py_round_matches_python_ties() {
    assert_eq!(py_round(0.5, 0).to_bits(), 0.0f64.to_bits());
    assert_eq!(py_round(1.5, 0).to_bits(), 2.0f64.to_bits());
    assert_eq!(py_round(2.5, 0).to_bits(), 2.0f64.to_bits());
    assert_eq!(py_round(2.675, 2).to_bits(), 2.67f64.to_bits());
    assert_eq!(py_round(0.125, 2).to_bits(), 0.12f64.to_bits());
    assert_eq!(py_round(-0.5, 0).to_bits(), (-0.0f64).to_bits());
    assert!(py_round(-0.5, 0).is_sign_negative());
    // Where Python's round is not a half-away-from-zero operation.
    assert_eq!(py_round(-1.5, 0).to_bits(), (-2.0f64).to_bits());
    assert_eq!(py_round(100.04, 1).to_bits(), 100.0f64.to_bits());
    // CPython cutoffs: x unchanged for ndigits > 22, 0.0 * x for ndigits < -23.
    let x = 0.1234567890123456;
    assert_eq!(py_round(x, 24).to_bits(), x.to_bits());
    assert_eq!(py_round(-5.0, -24).to_bits(), (-0.0f64).to_bits());
    assert_eq!(py_round(5.0, -23).to_bits(), 0.0f64.to_bits());
}

#[test]
fn helpers_match_oracle_for_every_entry() {
    let oracle: Value = serde_json::from_str(ORACLE).expect("oracle json");
    let models = oracle["models"].as_array().expect("models");
    let quants: Vec<&str> = oracle["quants"]
        .as_array()
        .expect("quants")
        .iter()
        .map(|q| q.as_str().expect("quant name"))
        .collect();
    let contexts: Vec<i64> = oracle["contexts"]
        .as_array()
        .expect("contexts")
        .iter()
        .map(|c| c.as_i64().expect("context"))
        .collect();
    assert_eq!(contexts, vec![2048, 4096, 131072]);

    let entries = catalog();
    assert_eq!(entries.len(), models.len());

    for (index, (model, expected)) in entries.iter().zip(models).enumerate() {
        let name = expected["name"].as_str().expect("name");
        let label = format!("entry {index} ({name})");
        assert_eq!(model["name"].as_str(), Some(name), "{label}: name");

        assert_float_bits(
            params_b(model),
            &expected["params_b"],
            &format!("{label} params_b"),
        );
        assert_float_bits(
            active_params_b(model),
            &expected["active_params_b"],
            &format!("{label} active_params_b"),
        );
        assert_eq!(
            Some(infer_use_case(model)),
            expected["use_case"].as_str(),
            "{label}: use_case"
        );
        assert_eq!(
            is_prequantized(model),
            expected["prequantized"]
                .as_bool()
                .expect("prequantized bool"),
            "{label}: prequantized"
        );

        let estimates = expected["estimate_memory_gb"]
            .as_object()
            .expect("estimate_memory_gb");
        assert_eq!(estimates.len(), contexts.len(), "{label}: context count");
        for ctx in &contexts {
            let by_quant = estimates
                .get(&ctx.to_string())
                .unwrap_or_else(|| panic!("{label}: missing ctx {ctx}"))
                .as_object()
                .expect("quant estimates");
            assert_eq!(
                by_quant.len(),
                quants.len(),
                "{label}: quant count at {ctx}"
            );
            for quant in &quants {
                let want = by_quant
                    .get(*quant)
                    .unwrap_or_else(|| panic!("{label}: missing quant {quant}"));
                // Text comparison is safe because the oracle contains no
                // exponent-form numbers (task 1 enforces it); a regenerated
                // oracle that wrote 1e-07 would need a value-based comparison.
                let got =
                    serde_json::to_string(&Value::from(estimate_memory_gb(model, quant, *ctx)))
                        .expect("serialize estimate");
                let want = serde_json::to_string(want).expect("serialize oracle estimate");
                assert_eq!(got, want, "{label}: estimate {quant} at ctx {ctx}");
            }
        }
    }
}

#[test]
fn quantization_inference_ignores_whitespace_boundaries() {
    // models.py:86-95 accepts only start/end and `-`, `_`, `/`: whitespace is
    // never a boundary, on either side of the token.
    for name in [
        "foo nf4",
        "foo-nf4 bar",
        "x fp4 y",
        "a w4a16 b",
        "nf4 model",
        "fp4 y",
        "w4a16 b",
    ] {
        assert_eq!(infer_quantization_from_name(name), "", "{name}");
    }
    for (name, quant) in [
        ("foo-nf4", "NF4"),
        ("x-fp4-y", "FP4"),
        ("a-w4a16-b", "W4A16"),
        ("nf4-model", "NF4"),
        ("fp4-y", "FP4"),
        ("w4a16-b", "W4A16"),
        ("x/nf4/y", "NF4"),
        ("a_fp4_b", "FP4"),
    ] {
        assert_eq!(infer_quantization_from_name(name), quant, "{name}");
    }
}

#[test]
fn prequantized_detection_accepts_whitespace_boundaries() {
    // Expected values checked with `python -B` against the unchanged
    // models.py:123-135: whitespace is a legal *trailing* boundary after
    // fp8/8bit/int8bit but never a leading one.
    let cases: &[(&str, Option<&str>, bool, bool)] = &[
        ("acme-fp8 model", None, false, true),
        ("acme fp8 model", None, false, false),
        ("acme-fp8", None, false, true),
        ("acme-fp8\tmodel", None, false, true),
        ("acme-8bit model", None, false, true),
        ("acme 8bit model", None, false, false),
        ("acme-8bit", None, false, true),
        ("acme-int8bit model", None, false, true),
        ("acme int8bit model", None, false, false),
        ("acme", Some("fp8"), false, false),
        ("acme", Some("x-fp8 model"), false, true),
        ("acme-fp8 model", None, true, true),
        ("acme-8bit model", None, true, false),
        ("acme-iw4a16 model", None, false, false),
        ("acme-w4a16 model", None, false, false),
    ];
    for &(name, format, is_gguf, expected) in cases {
        let mut model = serde_json::json!({ "name": name });
        if let Some(format) = format {
            model["format"] = Value::from(format);
        }
        if is_gguf {
            model["is_gguf"] = Value::from(true);
        }
        assert_eq!(
            is_prequantized(&model),
            expected,
            "{name} format={format:?} gguf={is_gguf}"
        );
    }
}

#[test]
fn serde_json_parses_floats_to_the_nearest_double() {
    // Without the crate-wide float_roundtrip feature serde_json parses this as
    // 0.910079225028608, one ulp away from the oracle value.
    let parsed: Value = serde_json::from_str("0.9100792250286079").expect("float");
    assert_eq!(parsed.as_f64().expect("f64").to_bits(), 0x3fed1f5e77888a69);
}

#[test]
fn normalized_quantization_counts_match_python() {
    let mut counts = std::collections::BTreeMap::new();
    for model in catalog() {
        let quant = model["quantization"].as_str().unwrap_or("");
        *counts.entry(quant.to_string()).or_insert(0usize) += 1;
    }
    let expected: std::collections::BTreeMap<String, usize> = PYTHON_QUANTIZATION_COUNTS
        .iter()
        .map(|(quant, count)| ((*quant).to_string(), *count))
        .collect();
    assert_eq!(counts, expected);
    assert_eq!(counts.values().sum::<usize>(), 911);
}
