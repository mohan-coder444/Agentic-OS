// Fit scoring and ranking, ported from backend/services/cookbook/hwfit/fit.py.
//
// The oracle in rust/stage4/oracle/scoring/<profile>.json was captured from the
// unchanged Python scorer (task 1). Every comparison goes through `diff`, which
// parses both sides as serde_json::Value and compares numbers by exact f64 bit
// pattern plus an int-versus-float kind check. Text comparison would be wrong:
// Python prints 1e-05 where serde_json prints 1e-5, and a score of 100 is an
// int in Python where 100.0 is a float. Both spellings must survive the port.

use std::fs;
use std::path::{Path, PathBuf};

use nexus_desktop::core::cookbook::fit::{
    RankOptions, System, analyze_model, rank_models, sort_rows, version_key,
};
use serde_json::{Map, Value};

const PROFILES: &[&str] = &[
    "amd-igpu",
    "apple-mps",
    "case-103",
    "cpu-64g",
    "nvidia-24g",
    "nvidia-2x24g",
    "nvidia-6g",
    "rocm-rdna",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&read_text(path))
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn profile_path(name: &str) -> PathBuf {
    repo_root().join(format!("rust/stage4/profiles/{name}.json"))
}

fn oracle_path(name: &str) -> PathBuf {
    repo_root().join(format!("rust/stage4/oracle/scoring/{name}.json"))
}

/// The `system` map for a profile, key order included.
fn profile_system(name: &str) -> System {
    read_json(&profile_path(name))
        .as_object()
        .unwrap_or_else(|| panic!("{name}: profile is not an object"))
        .clone()
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// First difference between `got` and `want`, as a path-qualified message, or
/// None when they are identical. Objects must carry the same keys in the same
/// order; numbers must have the same int/float kind and, for floats, the same
/// bits.
fn diff(got: &Value, want: &Value, path: &str) -> Option<String> {
    match (got, want) {
        (Value::Number(got_number), Value::Number(want_number)) => {
            if want_number.is_f64() {
                if !got_number.is_f64() {
                    return Some(format!(
                        "{path}: kind mismatch, got int {got_number}, want float {want_number}"
                    ));
                }
                let got_value = got_number.as_f64().expect("f64");
                let want_value = want_number.as_f64().expect("f64");
                if got_value.to_bits() == want_value.to_bits() {
                    None
                } else {
                    Some(format!(
                        "{path}: got {got_value:?} (bits {:#018x}), want {want_value:?} (bits {:#018x})",
                        got_value.to_bits(),
                        want_value.to_bits()
                    ))
                }
            } else {
                if got_number.is_f64() {
                    return Some(format!(
                        "{path}: kind mismatch, got float {got_number}, want int {want_number}"
                    ));
                }
                if got_number == want_number {
                    None
                } else {
                    Some(format!(
                        "{path}: got int {got_number}, want int {want_number}"
                    ))
                }
            }
        }
        (Value::Array(got_items), Value::Array(want_items)) => {
            if got_items.len() != want_items.len() {
                return Some(format!(
                    "{path}: length {} vs {}",
                    got_items.len(),
                    want_items.len()
                ));
            }
            for (index, (got_item, want_item)) in got_items.iter().zip(want_items).enumerate() {
                if let Some(found) = diff(got_item, want_item, &format!("{path}[{index}]")) {
                    return Some(found);
                }
            }
            None
        }
        (Value::Object(got_map), Value::Object(want_map)) => {
            let got_keys: Vec<&String> = got_map.keys().collect();
            let want_keys: Vec<&String> = want_map.keys().collect();
            if got_keys != want_keys {
                return Some(format!(
                    "{path}: key order or set mismatch, got {got_keys:?}, want {want_keys:?}"
                ));
            }
            for (key, got_value) in got_map {
                if let Some(found) = diff(
                    got_value,
                    want_map.get(key).expect("key checked above"),
                    &format!("{path}.{key}"),
                ) {
                    return Some(found);
                }
            }
            None
        }
        _ => {
            if got == want {
                None
            } else {
                Some(format!(
                    "{path}: got {} {got}, want {} {want}",
                    kind(got),
                    kind(want)
                ))
            }
        }
    }
}

/// app.py:401-411, copied because the oracle capture applies it to the request
/// before calling rank_models.
fn zero_gpu(system: &mut System) {
    system.insert("has_gpu".to_string(), Value::Bool(false));
    system.insert("gpu_vram_gb".to_string(), Value::from(0));
    system.insert("gpu_count".to_string(), Value::from(0));
    system.insert("gpu_only".to_string(), Value::Bool(false));
    system.remove("active_group");
}

fn options_from_args(args: &Value) -> RankOptions {
    let string = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
    RankOptions {
        use_case: string("use_case"),
        limit: args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize,
        search: string("search"),
        sort: args
            .get("sort")
            .and_then(Value::as_str)
            .unwrap_or("score")
            .to_string(),
        quant: string("quant"),
        target_context: args.get("target_context").and_then(Value::as_i64),
        fit_only: args
            .get("fit_only")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

#[test]
fn all_ranked_rows_match_oracle_for_every_profile() {
    for name in PROFILES {
        let oracle = read_json(&oracle_path(name));
        let system = oracle["system"]
            .as_object()
            .unwrap_or_else(|| panic!("{name}: oracle system"))
            .clone();
        let options = RankOptions {
            limit: 100_000,
            ..Default::default()
        };
        let rows = Value::Array(rank_models(&system, &options));
        if let Some(found) = diff(&rows, &oracle["all"], &format!("{name}.all")) {
            panic!("{name}: first differing entry: {found}");
        }
    }
}

#[test]
fn every_oracle_case_matches() {
    const ALLOWED_ARGS: &[&str] = &[
        "limit",
        "gpu_count",
        "use_case",
        "search",
        "sort",
        "quant",
        "target_context",
        "fit_only",
    ];
    for name in PROFILES {
        let oracle = read_json(&oracle_path(name));
        let system = oracle["system"]
            .as_object()
            .unwrap_or_else(|| panic!("{name}: oracle system"))
            .clone();
        let cases = oracle["cases"].as_array().expect("cases");
        assert!(!cases.is_empty(), "{name}: no cases");
        for (index, case) in cases.iter().enumerate() {
            let args = &case["args"];
            let args_map = args.as_object().expect("case args");
            for key in args_map.keys() {
                assert!(
                    ALLOWED_ARGS.contains(&key.as_str()),
                    "{name}.cases[{index}]: unknown arg {key} (the test would silently ignore it)"
                );
            }
            let mut case_system = system.clone();
            if args.get("gpu_count").and_then(Value::as_str) == Some("0") {
                zero_gpu(&mut case_system);
            }
            let rows = Value::Array(rank_models(&case_system, &options_from_args(args)));
            if let Some(found) = diff(
                &rows,
                &case["rows"],
                &format!("{name}.cases[{index}] args={args}"),
            ) {
                panic!("{name}.cases[{index}] args={args}: first differing entry: {found}");
            }
        }
    }
}

#[test]
fn case_103_serialized_body_equals_recording() {
    // The route serializes {"system": …,"models": …} with serde_json, so this is
    // the one comparison that is text, not parsed values. The recording masks the
    // only profile input that is not in it with `[..]`; the pinned value is 6.2.
    let mut system = profile_system("case-103");
    zero_gpu(&mut system);
    let options = RankOptions {
        limit: 5,
        ..Default::default()
    };
    let rows = rank_models(&system, &options);

    let mut body = Map::new();
    body.insert("system".to_string(), Value::Object(system));
    body.insert("models".to_string(), Value::Array(rows));
    let got = serde_json::to_string(&Value::Object(body)).expect("serialize body");

    let recorded = read_text(&repo_root().join("rust/app-cases/http/103-cookbook-models.body"));
    assert_eq!(recorded.matches("[..]").count(), 1, "wildcard count");
    let want = recorded.replace("[..]", "\"available_ram_gb\":6.2");
    assert_eq!(got, want);
}

fn synthetic_model(name: &str, provider: &str) -> Value {
    serde_json::json!({
        "name": name,
        "provider": provider,
        "parameter_count": "7B",
        "parameters_raw": 7_000_000_000_i64,
        "recommended_ram_gb": 8.0,
        "quantization": "Q4_K_M",
        "context_length": 32768,
        "use_case": "chat",
        "release_date": "2026-01-02",
    })
}

fn row_for(model: &Value, system: &System) -> Value {
    analyze_model(model, system, None, None, None)
        .unwrap_or_else(|| panic!("{} did not produce a row", model["name"]))
}

fn assert_same(got: &Value, want: &Value, label: &str) {
    if let Some(found) = diff(got, want, label) {
        panic!("{found}");
    }
}

/// A synthetic 7B model whose only varying field is `context_length`, scored
/// against the `cpu-64g` profile.
fn synthetic_at_context(context_length: Value) -> Value {
    let mut model = synthetic_model("vendor/synthetic-7b", "vendor");
    model["context_length"] = context_length;
    model
}

fn expected_row(json_text: &str) -> Value {
    serde_json::from_str(json_text).expect("expected row json")
}

// Expected rows printed by the unchanged Python scorer:
//   python -B -c "import sys; sys.path.insert(0,'backend/services/cookbook');
//     from hwfit.fit import analyze_model; ..." with the cpu-64g profile and the
//   synthetic model above (analyze_model(model, system)).
const PY_INT_CONTEXT: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":false,"use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":8192,"required_gb":5.0,"speed_tps":11.5,"score":60.3,"scores":{"quality":70.0,"speed":28.7,"fit":67.8,"context":100},"gguf_sources":[],"context_length":8192,"release_date":"2026-01-02","target_context":null}"#;

const PY_FLOAT_CONTEXT: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":false,"use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":8192.0,"required_gb":5.0,"speed_tps":11.5,"score":60.3,"scores":{"quality":70.0,"speed":28.7,"fit":67.8,"context":100},"gguf_sources":[],"context_length":8192.0,"release_date":"2026-01-02","target_context":null}"#;

const PY_FLOAT_CONTEXT_TARGET_SMALLER: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":false,"use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":4096,"required_gb":4.8,"speed_tps":11.5,"score":60.2,"scores":{"quality":70.0,"speed":28.7,"fit":67.5,"context":100},"gguf_sources":[],"context_length":8192.0,"release_date":"2026-01-02","target_context":4096}"#;

const PY_FLOAT_CONTEXT_TARGET_BIGGER: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":false,"use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":8192.0,"required_gb":5.0,"speed_tps":11.5,"score":60.3,"scores":{"quality":70.0,"speed":28.7,"fit":67.8,"context":100},"gguf_sources":[],"context_length":8192.0,"release_date":"2026-01-02","target_context":16384}"#;

const PY_IS_MOE_ONE: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":1,"use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":8192,"required_gb":5.0,"speed_tps":11.5,"score":60.3,"scores":{"quality":70.0,"speed":28.7,"fit":67.8,"context":100},"gguf_sources":[],"context_length":8192,"release_date":"2026-01-02","target_context":null}"#;

const PY_IS_MOE_STRING: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":"false","use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":8192,"required_gb":5.0,"speed_tps":11.5,"score":60.3,"scores":{"quality":70.0,"speed":28.7,"fit":67.8,"context":100},"gguf_sources":[],"context_length":8192,"release_date":"2026-01-02","target_context":null}"#;

const PY_IS_MOE_ABSENT: &str = r#"{"name":"vendor/synthetic-7b","provider":"vendor","parameter_count":"7B","params_b":7.0,"is_moe":false,"use_case":"chat","fit_level":"marginal","run_mode":"cpu_only","quant":"Q4_K_M","context":8192,"required_gb":5.0,"speed_tps":11.5,"score":60.3,"scores":{"quality":70.0,"speed":28.7,"fit":67.8,"context":100},"gguf_sources":[],"context_length":8192,"release_date":"2026-01-02","target_context":null}"#;

#[test]
fn float_context_length_is_kept_as_float() {
    // fit.py keeps model.get("context_length", 4096) as whatever number it is,
    // so a JSON float survives min(), the memory estimate and the row.
    let system = profile_system("cpu-64g");
    let model = synthetic_at_context(Value::from(8192.0));
    let row = row_for(&model, &system);
    assert_same(&row, &expected_row(PY_FLOAT_CONTEXT), "float context");
    // min(model_ctx, target_context) in Python returns target_context only when
    // it is strictly smaller; a tie keeps the model's kind.
    let smaller =
        analyze_model(&model, &system, None, None, Some(4096)).expect("row at target 4096");
    assert_same(
        &smaller,
        &expected_row(PY_FLOAT_CONTEXT_TARGET_SMALLER),
        "float context, smaller target",
    );
    let bigger =
        analyze_model(&model, &system, None, None, Some(16384)).expect("row at target 16384");
    assert_same(
        &bigger,
        &expected_row(PY_FLOAT_CONTEXT_TARGET_BIGGER),
        "float context, bigger target",
    );
}

#[test]
fn int_context_length_stays_int() {
    let system = profile_system("cpu-64g");
    let model = synthetic_at_context(Value::from(8192));
    let row = row_for(&model, &system);
    assert_same(&row, &expected_row(PY_INT_CONTEXT), "int context");
}

#[test]
fn is_moe_is_emitted_verbatim() {
    // fit.py emits model.get("is_moe", False) itself, not its truthiness, so a
    // non-bool value such as 1 or "false" reaches the row unchanged even though
    // scoring still treats it as truthy.
    let system = profile_system("cpu-64g");
    for (value, expected) in [
        (Some(Value::from(1)), PY_IS_MOE_ONE),
        (Some(Value::from("false")), PY_IS_MOE_STRING),
        (None, PY_IS_MOE_ABSENT),
    ] {
        let mut model = synthetic_at_context(Value::from(8192));
        if let Some(value) = value {
            model["is_moe"] = value;
        }
        let row = row_for(&model, &system);
        assert_same(&row, &expected_row(expected), "is_moe");
    }
}

#[test]
fn equal_score_and_equal_version_key_keep_catalog_order() {
    let system = profile_system("cpu-64g");
    let alpha = row_for(&synthetic_model("alpha/same-M2", "alpha"), &system);
    let zeta = row_for(&synthetic_model("zeta/same-M2", "zeta"), &system);
    // Same params, quant and hardware: only the provider prefix differs.
    assert_eq!(alpha["score"], zeta["score"]);
    assert_eq!(alpha["scores"], zeta["scores"]);
    assert_eq!(
        version_key("alpha/same-M2").to_bits(),
        version_key("zeta/same-M2").to_bits()
    );

    // Python's sort is stable: equal (score, version_key) keys keep the order
    // they were appended in, whichever way around that is.
    let mut rows = vec![zeta.clone(), alpha.clone()];
    sort_rows(&mut rows, "score");
    assert_eq!(rows[0]["name"], "zeta/same-M2");
    assert_eq!(rows[1]["name"], "alpha/same-M2");

    let mut rows = vec![alpha, zeta];
    sort_rows(&mut rows, "score");
    assert_eq!(rows[0]["name"], "alpha/same-M2");
    assert_eq!(rows[1]["name"], "zeta/same-M2");
}

#[test]
fn version_key_breaks_score_ties() {
    // fit.py:474-499: the first letter-directly-followed-by-a-number marker wins,
    // a bare integer >= 100 is a param count, and a name with no marker scores
    // 0.0. "x-2" and "x-10" carry no marker: no letter touches a digit.
    assert_eq!(version_key("x-2").to_bits(), 0.0_f64.to_bits());
    assert_eq!(version_key("x-10").to_bits(), 0.0_f64.to_bits());
    assert_eq!(version_key("vendor/x2").to_bits(), 2.0_f64.to_bits());
    assert_eq!(version_key("vendor/x10").to_bits(), 10.0_f64.to_bits());
    assert_eq!(version_key("Qwen3.6-35B").to_bits(), 3.6_f64.to_bits());
    assert_eq!(version_key("Qwen3-235B").to_bits(), 3.0_f64.to_bits());
    assert_eq!(version_key("MiniMax-M2.7").to_bits(), 2.7_f64.to_bits());
    assert_eq!(version_key("M2").to_bits(), 2.0_f64.to_bits());
    assert_eq!(version_key("").to_bits(), 0.0_f64.to_bits());
    assert_eq!(version_key("no-version-here").to_bits(), 0.0_f64.to_bits());

    // Equal composite scores: the higher version key ranks first.
    let system = profile_system("cpu-64g");
    let low = row_for(&synthetic_model("vendor/x2", "vendor"), &system);
    let high = row_for(&synthetic_model("vendor/x10", "vendor"), &system);
    assert_eq!(low["score"], high["score"]);
    let mut rows = vec![low, high];
    sort_rows(&mut rows, "score");
    assert_eq!(rows[0]["name"], "vendor/x10");
}

#[test]
fn image_gen_branch_matches_python_when_present() {
    // fit.py:533-568 reads `services.hwfit.image_models`, which does not exist in
    // this tree, so Python's guarded import fails, rank_image_models is None and
    // the image_gen branch returns an empty list. The oracle confirms it.
    for name in PROFILES {
        let oracle = read_json(&oracle_path(name));
        let case = oracle["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .find(|case| case["args"]["use_case"] == "image_gen")
            .unwrap_or_else(|| panic!("{name}: no image_gen case"));
        assert_eq!(case["rows"], Value::Array(Vec::new()), "{name}");
        let system = oracle["system"].as_object().expect("system").clone();
        let rows = rank_models(
            &system,
            &RankOptions {
                use_case: Some("image_gen".to_string()),
                ..Default::default()
            },
        );
        assert!(rows.is_empty(), "{name}: image_gen must return no rows");
    }
}

#[test]
fn zero_param_models_are_dropped() {
    // fit.py:300-302: analyze_model returns None for params_b <= 0 before it
    // touches hardware at all.
    let system = profile_system("cpu-64g");
    for model in [
        serde_json::json!({ "name": "zero/raw", "parameters_raw": 0 }),
        serde_json::json!({ "name": "zero/count", "parameter_count": "0B" }),
        serde_json::json!({ "name": "zero/none" }),
    ] {
        assert!(
            analyze_model(&model, &system, None, None, None).is_none(),
            "{} should be dropped",
            model["name"]
        );
    }
    // A normal row still scores, so the check is not swallowing everything.
    assert!(
        analyze_model(
            &synthetic_model("ok/model", "ok"),
            &system,
            None,
            None,
            None
        )
        .is_some()
    );
}
