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
    active_params_b, catalog, estimate_memory_gb, infer_use_case, is_prequantized, params_b,
    py_round,
};
use serde_json::Value;

const ORACLE: &str = include_str!("../../../rust/stage4/oracle/helpers.json");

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
                let got =
                    serde_json::to_string(&Value::from(estimate_memory_gb(model, quant, *ctx)))
                        .expect("serialize estimate");
                let want = serde_json::to_string(want).expect("serialize oracle estimate");
                assert_eq!(got, want, "{label}: estimate {quant} at ctx {ctx}");
            }
        }
    }
}
