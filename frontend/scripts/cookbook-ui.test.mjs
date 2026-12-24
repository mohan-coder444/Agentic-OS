import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import {
  apiErrorText,
  createLatestGuard,
  deleteDownloadBody,
  downloadedPath,
  downloadJobPath,
  downloadRowState,
  errorText,
  hfTokenNotice,
  isActiveModel,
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

// Runs the real handlers from Cookbook.jsx against deferred API calls.
function cookbookHarness() {
  const source = readFileSync(new URL("../src/components/Cookbook.jsx", import.meta.url), "utf8");
  const grab = (name) => source.match(new RegExp(`^  const ${name} = .*?^  };`, "ms"))[0];
  const calls = [];
  const events = [];
  const sandbox = {
    configuring: null,
    cfgForm: null,
    schema: null,
    error: "",
    cmd: "",
    fetchServeCalls: 0,
    previewGuard: createLatestGuard(),
    configGuard: createLatestGuard(),
    servePath,
    apiError: apiErrorText,
    api: {
      get: (url) => new Promise((resolve, reject) => calls.push({ method: "get", url, resolve, reject })),
      post: (url, body) => new Promise((resolve, reject) => calls.push({ method: "post", url, body, resolve, reject })),
    },
  };
  Object.assign(sandbox, {
    setSchema: (v) => { sandbox.schema = v; },
    setCfgForm: (v) => { sandbox.cfgForm = v; },
    setCfgCmd: (v) => { sandbox.cmd = v; },
    setConfiguring: (v) => { sandbox.configuring = v; events.push(["configuring", v]); },
    setError: (v) => { sandbox.error = v; events.push(["error", v]); },
    fetchServe: () => { sandbox.fetchServeCalls += 1; },
  });
  const handlers = runInNewContext(
    `${grab("openConfigure")}\n${grab("saveConfigure")}\n${grab("closeConfigure")}\n({ openConfigure, saveConfigure, closeConfigure })`,
    sandbox
  );
  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
  const find = (url) => calls.filter((c) => c.url === url);
  const answerOpen = async (name, cfg, schemaTag) => {
    const schemaCall = calls.filter((c) => c.url === "/cookbook/serve/options/schema").at(-1);
    const cfgCall = find(servePath(name, "/config")).at(-1);
    schemaCall.resolve({ data: { tag: schemaTag } });
    if (cfg instanceof Error) cfgCall.reject(cfg);
    else cfgCall.resolve({ data: cfg });
    await flush();
  };
  return { sandbox, handlers, calls, events, flush, find, answerOpen };
}

const cfgOf = (backend) => ({ backend, port: 8000, options: {} });

test("late_open_for_a_cannot_overwrite_b", async () => {
  const h = cookbookHarness();
  // Open A, then B before A answers. Use grabbed schema calls per open in order.
  const openA = h.handlers.openConfigure("model-a:1");
  const aSchema = h.calls[0];
  const aCfg = h.calls[1];
  const openB = h.handlers.openConfigure("model-b:2");
  const bSchema = h.calls[2];
  const bCfg = h.calls[3];
  bSchema.resolve({ data: { tag: "schema-b" } });
  bCfg.resolve({ data: cfgOf("ollama") });
  await openB;
  aSchema.resolve({ data: { tag: "schema-a" } });
  aCfg.resolve({ data: cfgOf("vllm") });
  await openA;
  assert.equal(h.sandbox.configuring, "model-b:2");
  assert.equal(h.sandbox.cfgForm.backend, "ollama");
  assert.equal(h.sandbox.schema.tag, "schema-b");
  assert.equal(h.sandbox.error, "");
});

test("late_open_error_for_a_is_suppressed_and_current_error_is_shown", async () => {
  const h = cookbookHarness();
  const openA = h.handlers.openConfigure("model-a");
  const [aSchema, aCfg] = h.calls;
  const openB = h.handlers.openConfigure("model-b");
  const [bSchema, bCfg] = h.calls.slice(2);
  bSchema.resolve({ data: null });
  bCfg.resolve({ data: cfgOf("ollama") });
  await openB;
  aSchema.resolve({ data: null });
  aCfg.reject(Object.assign(new Error("A failed"), { response: { data: { detail: "A detail" } } }));
  await openA;
  assert.equal(h.sandbox.error, "");
  assert.equal(h.sandbox.configuring, "model-b");

  // The newest open still reports its own failure.
  const openC = h.handlers.openConfigure("model-c");
  const [cSchema, cCfg] = h.calls.slice(4);
  cSchema.resolve({ data: null });
  cCfg.reject(Object.assign(new Error("C failed"), { response: { data: { detail: "C detail" } } }));
  await openC;
  assert.equal(h.sandbox.error, "C detail");
});

test("close_invalidates_an_open_in_flight", async () => {
  const h = cookbookHarness();
  const open = h.handlers.openConfigure("model-a");
  h.handlers.closeConfigure();
  h.calls[0].resolve({ data: null });
  h.calls[1].resolve({ data: cfgOf("ollama") });
  await open;
  assert.equal(h.sandbox.configuring, null);
  assert.equal(h.sandbox.cfgForm, null);
});

test("late_save_for_a_does_not_close_b_or_show_stale_errors_but_still_refreshes", async () => {
  const h = cookbookHarness();
  const openA = h.handlers.openConfigure("model-a");
  h.calls[0].resolve({ data: null });
  h.calls[1].resolve({ data: cfgOf("ollama") });
  await openA;
  assert.equal(h.sandbox.configuring, "model-a");

  const saveA = h.handlers.saveConfigure();
  const saveCall = h.calls[2];
  assert.equal(saveCall.method, "post");
  assert.equal(saveCall.url, "/cookbook/serve/model-a/config");

  const openB = h.handlers.openConfigure("model-b");
  h.calls[3].resolve({ data: null });
  h.calls[4].resolve({ data: cfgOf("ollama") });
  await openB;
  assert.equal(h.sandbox.configuring, "model-b");

  saveCall.resolve({ data: { rejected: ["bad-flag"] } });
  await saveA;
  assert.equal(h.sandbox.configuring, "model-b");
  assert.equal(h.sandbox.error, "");
  assert.equal(h.sandbox.fetchServeCalls, 1);
});

test("late_save_failure_for_a_is_suppressed_and_current_save_closes_and_refreshes", async () => {
  const h = cookbookHarness();
  const openA = h.handlers.openConfigure("model-a");
  h.calls[0].resolve({ data: null });
  h.calls[1].resolve({ data: cfgOf("ollama") });
  await openA;
  const saveA = h.handlers.saveConfigure();
  const aCall = h.calls[2];
  const openB = h.handlers.openConfigure("model-b");
  h.calls[3].resolve({ data: null });
  h.calls[4].resolve({ data: cfgOf("ollama") });
  await openB;
  aCall.reject(Object.assign(new Error("save A failed"), { response: { data: { detail: "A" } } }));
  await saveA;
  assert.equal(h.sandbox.error, "");
  assert.equal(h.sandbox.configuring, "model-b");

  const saveB = h.handlers.saveConfigure();
  h.calls[5].resolve({ data: { rejected: [] } });
  await saveB;
  assert.equal(h.sandbox.configuring, null);
  assert.equal(h.sandbox.fetchServeCalls, 1);
  assert.equal(h.sandbox.error, "");
});

test("open_and_save_guard_is_separate_from_the_preview_guard", () => {
  const src = readFileSync(new URL("../src/components/Cookbook.jsx", import.meta.url), "utf8");
  assert.match(src, /configGuard/);
  assert.match(src, /previewGuard/);
});

test("hf_token_notice_is_desktop_specific_and_web_is_unchanged", () => {
  const text = (n) => `${n.before}HF_TOKEN=hf_… to ${n.envFile}${n.after}`;
  assert.equal(
    text(hfTokenNotice(true)),
    "No HuggingFace token set. Add HF_TOKEN=hf_… to backend/services/cookbook/.env in the selected project folder, then restart Nexus AI."
  );
  const desktop = text(hfTokenNotice(true));
  for (const banned of ["container", "MB/s", "throttled", "speed"]) assert.ok(!desktop.includes(banned), banned);
  assert.equal(
    text(hfTokenNotice(false)),
    "No HuggingFace token set — downloads run throttled (~1–2 MB/s). Add HF_TOKEN=hf_… to backend/services/cookbook/.env and restart the cookbook container for full speed."
  );
  const tab = readFileSync(new URL("../src/components/DownloadsTab.jsx", import.meta.url), "utf8");
  assert.match(tab, /hfTokenNotice\(isDesktop\(\)\)/);
});


test("error_text_normalizes_every_detail_shape_to_a_string", () => {
  assert.equal(errorText("plain failure"), "plain failure");
  assert.equal(errorText({ message: "Model name is ambiguous", candidates: ["qwen3:8b", "qwen3:14b"] }), "Model name is ambiguous (candidates: qwen3:8b, qwen3:14b)");
  assert.equal(errorText({ message: "Gone" }), "Gone");
  assert.equal(
    errorText([{ loc: ["body", "port"], msg: "value is not a valid integer", type: "type_error" }, { msg: "field required" }]),
    "port: value is not a valid integer; field required"
  );
  assert.equal(errorText(["a", "b"]), "a; b");
  assert.equal(errorText(503), "503");
  for (const empty of [undefined, null, "", "   ", {}, [], { unrelated: 1 }]) {
    assert.equal(errorText(empty, "fallback"), "fallback");
  }
  const cyclic = {};
  cyclic.message = cyclic;
  assert.equal(typeof errorText(cyclic, "fallback"), "string");
  assert.equal(apiErrorText({ response: { data: { detail: { message: "m", candidates: ["a:1"] } } }, message: "Request failed with status code 409" }), "m (candidates: a:1)");
  assert.equal(apiErrorText({ response: { data: { detail: [{ msg: "bad" }] } }, message: "x" }), "bad");
  assert.equal(apiErrorText({ response: { data: {} }, message: "Network Error" }), "Network Error");
  assert.equal(apiErrorText({}, "Cookbook service unreachable"), "Cookbook service unreachable");
  assert.equal(apiErrorText(undefined), "Request failed");
});

test("active_badge_matches_full_tags_and_a_unique_displayed_base_only", () => {
  const names = (...n) => n.map((name) => ({ name }));
  // Exact full-name match.
  assert.equal(isActiveModel("qwen3:8b", "qwen3:8b", names("qwen3:8b", "qwen3:14b")), true);
  assert.equal(isActiveModel("qwen3:14b", "qwen3:8b", names("qwen3:8b", "qwen3:14b")), false);
  // Full active tag against the unique short base the server displays.
  assert.equal(isActiveModel("qwen3:8b", "qwen3", names("qwen3", "llama3")), true);
  assert.equal(isActiveModel("qwen3:8b", "llama3", names("qwen3", "llama3")), false);
  // A short base with a sibling is not unique, so it never matches.
  assert.equal(isActiveModel("qwen3:8b", "qwen3", names("qwen3", "qwen3:14b")), false);
  assert.equal(isActiveModel("qwen3:14b", "qwen3", names("qwen3", "qwen3:14b")), false);
  // Different explicit tags are never equal, and a short active name is not widened to a tag.
  assert.equal(isActiveModel("qwen3", "qwen3:8b", names("qwen3:8b")), false);
  assert.equal(isActiveModel("qwen3:8b", "qwen3:8b-q4", names("qwen3:8b-q4")), false);
  // Registry-style tags with a slash and no tag part.
  assert.equal(isActiveModel("hf.co/a/b:Q4", "hf.co/a/b", names("hf.co/a/b")), true);
  assert.equal(isActiveModel("", "qwen3", names("qwen3")), false);
  assert.equal(isActiveModel("qwen3:8b", "", names("")), false);
  // Plain string lists work too.
  assert.equal(isActiveModel("qwen3:8b", "qwen3", ["qwen3"]), true);
  // At most one row is the default.
  const list = names("qwen3", "qwen3:14b");
  assert.equal(list.filter((m) => isActiveModel("qwen3:14b", m.name, list)).length, 1);
});

function actionHarness({ served = [], activeModel = "", failure } = {}) {
  const source = readFileSync(new URL("../src/components/Cookbook.jsx", import.meta.url), "utf8");
  const grab = (name) => source.match(new RegExp(`^  const ${name} = .*?^  };`, "ms"))[0];
  const calls = [];
  const sandbox = {
    served,
    activeModel,
    error: "",
    job: null,
    include: null,
    fetchServeCalls: 0,
    servePath,
    downloadJobPath,
    downloadedPath,
    isActiveModel,
    apiError: apiErrorText,
    pollJob: () => {},
    watchDownloads: () => {},
    fetchDownloads: () => {},
    setCached: () => {},
    api: {},
  };
  for (const method of ["get", "post", "delete"]) {
    sandbox.api[method] = (url, body) => {
      calls.push({ method, url, body });
      return failure ? Promise.reject(failure) : Promise.resolve({ data: {} });
    };
  }
  Object.assign(sandbox, {
    setError: (v) => { sandbox.error = v; },
    setJob: (v) => { sandbox.job = v; },
    setActiveModel: (v) => { sandbox.activeModel = v; },
    fetchServe: () => { sandbox.fetchServeCalls += 1; },
  });
  const names = ["useInChat", "stopDownload", "deleteDownloaded", "stopServed", "startServed", "removeServed", "startDownload", "startServe", "previewCommand"];
  const handlers = runInNewContext(`${names.map(grab).join("\n")}\n({ ${names.join(", ")} })`, sandbox);
  return { sandbox, handlers, calls };
}

const STRUCTURED = {
  response: { data: { detail: { message: "Name is ambiguous", candidates: ["qwen3:8b", "qwen3:14b"] } } },
  message: "Request failed with status code 409",
};
const VALIDATION = { response: { data: { detail: [{ loc: ["body", "repo_id"], msg: "field required" }] } }, message: "422" };

test("every_cookbook_handler_reports_structured_errors_as_readable_text", async () => {
  const expected = "Name is ambiguous (candidates: qwen3:8b, qwen3:14b)";
  const h = actionHarness({ failure: STRUCTURED });
  const cases = [
    () => h.handlers.useInChat("qwen3"),
    () => h.handlers.stopDownload("job-1"),
    () => h.handlers.deleteDownloaded("org/Repo"),
    () => h.handlers.stopServed("qwen3"),
    () => h.handlers.startServed("qwen3"),
    () => h.handlers.removeServed("qwen3"),
  ];
  for (const run of cases) {
    h.sandbox.error = "";
    await run();
    assert.equal(h.sandbox.error, expected);
  }
  h.sandbox.configuring = { name: "x" };
  h.sandbox.cfgForm = { backend: "ollama", port: 8000 };
  await h.handlers.startDownload("org/Repo");
  assert.equal(h.sandbox.error, expected);
  assert.equal(h.sandbox.job.status, "error");
  assert.equal(h.sandbox.job.error, expected);
  await h.handlers.startServe("org/Repo");
  assert.equal(h.sandbox.job.error, expected);
  assert.equal(typeof h.sandbox.job.error, "string");

  const v = actionHarness({ failure: VALIDATION });
  await v.handlers.startDownload("org/Repo");
  assert.equal(v.sandbox.error, "repo_id: field required");
  assert.equal(v.sandbox.job.error, "repo_id: field required");
  const s = actionHarness({ failure: Object.assign(new Error("boom"), { response: { data: { detail: "plain" } } }) });
  await s.handlers.startServed("a");
  assert.equal(s.sandbox.error, "plain");
});

test("remove_clears_the_active_model_for_the_displayed_short_name_without_sibling_confusion", async () => {
  const served = [{ name: "qwen3" }, { name: "llama3:8b" }, { name: "llama3:70b" }];
  const short = actionHarness({ served, activeModel: "qwen3:8b" });
  await short.handlers.removeServed("qwen3");
  assert.equal(short.sandbox.activeModel, "");
  assert.equal(short.calls[0].method, "delete");
  assert.equal(short.calls[0].url, servePath("qwen3"));
  assert.equal(short.sandbox.fetchServeCalls, 1);

  // Removing a sibling does not clear another explicit tag.
  const sibling = actionHarness({ served, activeModel: "llama3:70b" });
  await sibling.handlers.removeServed("llama3:8b");
  assert.equal(sibling.sandbox.activeModel, "llama3:70b");
  assert.equal(sibling.calls[0].url, servePath("llama3:8b"));
  await sibling.handlers.removeServed("llama3:70b");
  assert.equal(sibling.sandbox.activeModel, "");

  const other = actionHarness({ served, activeModel: "qwen3:8b" });
  await other.handlers.removeServed("llama3:8b");
  assert.equal(other.sandbox.activeModel, "qwen3:8b");
});

test("cookbook_ui_has_no_raw_detail_or_job_error_rendering", () => {
  const read = (n) => readFileSync(new URL(`../src/components/${n}.jsx`, import.meta.url), "utf8");
  const cookbook = read("Cookbook");
  assert.ok(!/response\?\.data\?\.detail/.test(cookbook), "Cookbook uses apiErrorText, not raw detail");
  assert.ok(!/setError\(modRes\.data\.error\)/.test(cookbook));
  assert.ok(!/\{job\.error\}/.test(cookbook));
  assert.ok(!/\{j\.error\}/.test(read("DownloadsTab")));
  assert.match(read("DownloadsTab"), /errorText\(j\.error\)/);
  assert.match(read("RunningTab"), /isActiveModel\(activeModel, m\.name, served\)/);
});


// The vm harnesses inject helpers, so this checks the components' real import bindings.
test("components_bind_every_cookbook_helper_they_use_including_the_apiError_alias", async () => {
  const exported = Object.keys(await import("../src/ui/cookbookModels.js"));
  const read = (n) => readFileSync(new URL(`../src/components/${n}.jsx`, import.meta.url), "utf8");
  const bindingsOf = (src) => {
    const match = src.match(/import\s*\{([^}]*)\}\s*from\s*"\.\.\/ui\/cookbookModels"/);
    assert.ok(match, "imports cookbookModels");
    const local = new Map();
    for (const part of match[1].split(",").map((s) => s.trim()).filter(Boolean)) {
      const [imported, alias] = part.split(/\s+as\s+/);
      assert.ok(exported.includes(imported), `${imported} is exported by cookbookModels`);
      local.set(alias || imported, imported);
    }
    return local;
  };
  for (const name of ["Cookbook", "ConfigureModal", "DownloadsTab", "RunningTab"]) {
    const src = read(name);
    const local = bindingsOf(src);
    const body = src.replace(/import[\s\S]*?from\s*"[^"]+";/g, "");
    for (const helper of exported) {
      const alias = [...local].find(([, imported]) => imported === helper)?.[0] ?? helper;
      if (new RegExp(`(?<![\\w.])${alias}\\(`).test(body)) {
        assert.equal(local.get(alias), helper, `${name} uses ${alias}( without importing ${helper}`);
      }
    }
  }
  const cookbook = bindingsOf(read("Cookbook"));
  assert.equal(cookbook.get("apiError"), "apiErrorText");
  assert.equal(cookbook.get("errorText"), "errorText");
  assert.equal(cookbook.get("isActiveModel"), "isActiveModel");
  assert.equal(bindingsOf(read("RunningTab")).get("isActiveModel"), "isActiveModel");
  assert.equal(bindingsOf(read("DownloadsTab")).get("errorText"), "errorText");
  // Every identifier the components call that cookbookModels also defines is bound.
  assert.ok(!/(?<![\w.])apiErrorText\(/.test(read("Cookbook").replace(/import[\s\S]*?from\s*"[^"]+";/g, "")));
});
