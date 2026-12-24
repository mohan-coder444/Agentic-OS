import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  createLatestGuard,
  deleteDownloadBody,
  downloadedPath,
  downloadJobPath,
  downloadRowState,
  modelLabel,
  removeModelBody,
  servePath,
  visibleBackends,
} from "../src/ui/cookbookModels.js";

const BACKENDS = [
  { id: "ollama", label: "Ollama" },
  { id: "vllm", label: "vLLM", note: "CUDA host" },
  { id: "sglang", label: "SGLang" },
];

test("desktop_shows_only_ollama_unless_a_legacy_selection_exists", () => {
  assert.deepEqual(visibleBackends(BACKENDS, true, "ollama").map((b) => b.id), ["ollama"]);
  assert.deepEqual(visibleBackends(BACKENDS, true, "").map((b) => b.id), ["ollama"]);
  const legacy = visibleBackends(BACKENDS, true, "vllm");
  assert.deepEqual(legacy.map((b) => b.id), ["ollama", "vllm"]);
  assert.equal(legacy[0].legacy, undefined);
  assert.equal(legacy[1].legacy, true);
  assert.equal(legacy[1].note, "CUDA host");
  assert.deepEqual(visibleBackends(BACKENDS, true, "sglang").map((b) => b.id), ["ollama", "sglang"]);
  // The input list is not mutated by marking the legacy entry.
  assert.equal(BACKENDS[1].legacy, undefined);
  // A legacy selection missing from the schema is still shown, and Ollama is always present.
  assert.deepEqual(visibleBackends([], true, "vllm").map((b) => b.id), ["ollama", "vllm"]);
});

test("web_still_shows_all_three", () => {
  for (const selected of ["ollama", "vllm", "sglang"]) {
    const out = visibleBackends(BACKENDS, false, selected);
    assert.deepEqual(out, BACKENDS);
    assert.ok(out.every((b) => b.legacy === undefined));
  }
});

test("done_row_without_local_files_hides_progress_and_stays_deletable", () => {
  assert.deepEqual(downloadRowState({ status: "done", local_files: false }), {
    canDelete: true,
    badge: "no-local-copy",
    showProgress: false,
    note: "No local copy. The history entry can be removed.",
  });
  assert.deepEqual(downloadRowState({ status: "done", local_files: true }), {
    canDelete: true,
    badge: "local",
    showProgress: true,
  });
  // Rows written before local_files existed are treated as local.
  assert.equal(downloadRowState({ status: "done" }).badge, "local");
  assert.equal(downloadRowState({ status: "error" }).badge, "failed");
  assert.equal(downloadRowState({ status: "error" }).canDelete, true);
  assert.equal(downloadRowState({ status: "cancelled", bytes_done: 5 }).showProgress, true);
  assert.equal(downloadRowState({ status: "cancelled", bytes_done: 0 }).showProgress, false);
});

test("running_row_cannot_delete", () => {
  for (const status of ["queued", "listing", "sizing", "downloading", "preparing", "hashing", "uploading", "registering"]) {
    assert.deepEqual(downloadRowState({ status }), { canDelete: false, badge: "running", showProgress: true });
  }
});

test("model_names_with_colons_are_encoded_in_paths", () => {
  assert.equal(modelLabel("qwen3:8b-q4_K_M"), "qwen3:8b-q4_K_M");
  assert.equal(servePath("qwen3:8b"), "/cookbook/serve/qwen3%3A8b");
  assert.equal(servePath("qwen3:8b", "/config"), "/cookbook/serve/qwen3%3A8b/config");
  assert.equal(servePath("hf.co/a/b:Q4"), "/cookbook/serve/hf.co%2Fa%2Fb%3AQ4");
  assert.equal(downloadedPath("org/Repo-GGUF"), "/cookbook/downloaded/org/Repo-GGUF");
  assert.equal(downloadedPath("org/a b#c"), "/cookbook/downloaded/org/a%20b%23c");
  assert.equal(downloadJobPath("cookbook-dl-1", "/cancel"), "/cookbook/download/cookbook-dl-1/cancel");
  // Raw values are encoded exactly once, so a literal percent is not decoded twice.
  assert.equal(servePath("a%20b"), "/cookbook/serve/a%2520b");
});

test("delete_and_remove_copy_are_exact", () => {
  assert.equal(
    deleteDownloadBody("org/Repo-GGUF"),
    "org/Repo-GGUF local files and its history entry will be removed. Models registered in Ollama stay installed."
  );
  assert.equal(
    removeModelBody("qwen3:8b"),
    "qwen3:8b will be unregistered from Ollama through its API. Downloaded files stay on disk."
  );
  const src = ["DownloadsTab", "RunningTab"]
    .map((n) => readFileSync(new URL(`../src/components/${n}.jsx`, import.meta.url), "utf8"))
    .join("\n");
  assert.ok(!/HuggingFace cache/.test(src.match(/body:[^\n]*/g)?.join("\n") || ""));
  assert.ok(!/Downloaded weights stay in the cache/.test(src));
  assert.ok(!/removed from the local HuggingFace cache/.test(src));
});

test("latest_guard_drops_stale_results", () => {
  const guard = createLatestGuard();
  const first = guard.begin();
  const second = guard.begin();
  assert.equal(guard.isCurrent(first), false);
  assert.equal(guard.isCurrent(second), true);
  guard.invalidate();
  assert.equal(guard.isCurrent(second), false);
});

test("components_import_the_helpers", () => {
  const read = (n) => readFileSync(new URL(`../src/components/${n}.jsx`, import.meta.url), "utf8");
  for (const name of ["Cookbook", "ConfigureModal", "DownloadsTab", "RunningTab"]) {
    assert.match(read(name), /from "\.\.\/ui\/cookbookModels"/, `${name} imports cookbookModels`);
  }
  assert.match(read("ConfigureModal"), /import \{ isDesktop \} from "\.\.\/ui\/desktopBridge"/);
  assert.match(read("ConfigureModal"), /visibleBackends\(/);
  assert.match(read("DownloadsTab"), /downloadRowState\(/);
});

test("cookbook_component_has_no_unencoded_model_paths", () => {
  const src = readFileSync(new URL("../src/components/Cookbook.jsx", import.meta.url), "utf8");
  assert.ok(!/api\.(get|post|delete)\(`\/cookbook\/(serve|downloaded|download)\/\$\{/.test(src));
});
