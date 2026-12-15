import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";

// Exercises targeted website edits through codingAgent with mocked providers.
// No real model request is made: every provider call goes through fetch stubs
// installed below, keyed by the loopback Ollama and hosted endpoint URLs.
for (const key of [
  "GROQ_API_KEY", "MISTRAL_API_KEY", "OPENROUTER_API_KEY", "AWS_BEARER_TOKEN_BEDROCK",
  "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "OPENCODE_ZEN_API_KEY", "OPENCODE_GO_API_KEY",
  "GEMINI_API_KEY", "NEXUS_MISTRAL_CHAT_KEY", "NEXUS_OPENROUTER_CHAT_KEY",
]) {
  delete process.env[key];
}
process.env.LOCAL_LLM_URL = "http://host.docker.internal:11434/v1";
process.env.COOKBOOK_SERVICE_URL = "http://cookbook.test";
process.env.LOCAL_ONLY_MODE = "";
process.env.NEXUS_PREFER_LOCAL = "";

const { codingAgent } = await import("./coding.agent.js");
const { summary: ledgerSummary } = await import("../config/ledger.js");
const CODING_AGENT_URL = new URL("./coding.agent.js", import.meta.url).href;

const OLLAMA = "http://host.docker.internal:11434/v1/chat/completions";
const OLLAMA_NATIVE = "http://host.docker.internal:11434/api/chat";
const GEMINI = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";
const MISTRAL = "https://api.mistral.ai/v1/chat/completions";
const OPENROUTER = "https://openrouter.ai/api/v1/chat/completions";
const HOSTED_URLS = [GEMINI, MISTRAL, OPENROUTER];

const before = [
  {
    name: "index.html",
    content: "<!doctype html>\n<html lang=\"en\"><head><title>Old Title</title></head><body><main><h1>Welcome</h1><p>Keep me.</p></main></body></html>",
  },
  { name: "style.css", content: ":root{--accent:#b45309}\n.hero{color:var(--accent)}" },
  { name: "script.js", content: "document.querySelector('h1').textContent = 'Welcome';" },
];

const edits = (list) => JSON.stringify(list);

function withEnv(t, values) {
  const saved = { ...process.env };
  t.after(() => { process.env = saved; });
  process.env = { ...saved, LOCAL_ONLY_MODE: "", NEXUS_PREFER_LOCAL: "", ...values };
}

// One fetch stub for every provider. Local and hosted replies are mutable
// per test so a single test can queue several model answers.
function stubProviders(t) {
  const calls = [];
  const state = {
    localQueue: [],
    hostedQueue: [],
    localStatus: 200,
    hostedStatus: 200,
    localFinish: "stop",
    hostedFinish: "stop",
    cookbookOptions: {},
    nativePromptTokens: 4321,
    nativeEvalTokens: 321,
  };
  t.mock.method(globalThis, "fetch", async (url, options = {}) => {
    const body = options.body ? JSON.parse(options.body) : null;
    calls.push({ url: String(url), headers: options.headers || {}, body });
    if (url === "http://cookbook.test/serve/active") return Response.json({ name: "cookbook-default" });
    if (String(url).startsWith("http://cookbook.test/serve/") && String(url).endsWith("/config")) {
      return Response.json({ options: state.cookbookOptions });
    }
    if (url === OLLAMA_NATIVE) {
      if (state.localStatus !== 200) {
        return Response.json({ error: "SECRET_PROVIDER_DETAIL overflow" }, { status: state.localStatus });
      }
      const content = state.localQueue.length > 1 ? state.localQueue.shift() : state.localQueue[0];
      return Response.json({
        done: true,
        done_reason: state.localFinish,
        message: { content },
        prompt_eval_count: state.nativePromptTokens,
        eval_count: state.nativeEvalTokens,
      });
    }
    if (url === OLLAMA) {
      if (state.localStatus !== 200) return new Response("local unavailable", { status: state.localStatus });
      const content = state.localQueue.length > 1 ? state.localQueue.shift() : state.localQueue[0];
      return Response.json({ choices: [{ finish_reason: state.localFinish, message: { content } }] });
    }
    if (HOSTED_URLS.includes(String(url))) {
      if (state.hostedStatus !== 200) return new Response("hosted unavailable", { status: state.hostedStatus });
      const content = state.hostedQueue.length > 1 ? state.hostedQueue.shift() : state.hostedQueue[0];
      return Response.json({ choices: [{ finish_reason: state.hostedFinish, message: { content } }] });
    }
    assert.fail(`unexpected provider URL in test: ${url}`);
  });
  const posts = () => calls.filter((c) => c.body);
  return { calls, state, posts };
}

const ollamaPosts = (calls) => calls.filter((c) => c.url === OLLAMA && c.body);
const nativePosts = (calls) => calls.filter((c) => c.url === OLLAMA_NATIVE && c.body);
// Every local model request, whichever endpoint shape it used.
const localPosts = (calls) => calls.filter((c) => (c.url === OLLAMA || c.url === OLLAMA_NATIVE) && c.body);
const hostedPosts = (calls) => calls.filter((c) => HOSTED_URLS.includes(c.url) && c.body);

test("Auto edits run locally, change only the exact title text, and preserve every other file", async (t) => {
  const original = structuredClone(before);
  const { calls, state } = stubProviders(t);
  state.localQueue = [edits([
    { file: "index.html", find: "<title>Old Title</title>", replace: "<title>New Title</title>" },
  ])];

  const edited = await codingAgent({
    prompt: "Change the page title to New Title",
    model: "auto",
    baseFiles: before,
  });

  assert.equal(edited.artifacts[0].type, "project");
  assert.equal(typeof edited.artifacts[0].id, "number");
  const result = edited.artifacts[0];
  assert.equal(result.modelUsed, "local:qwen2.5-coder:3b");
  assert.deepEqual(result.files.map((f) => f.name), before.map((f) => f.name));
  assert.deepEqual(result.files[1], before[1]);
  assert.deepEqual(result.files[2], before[2]);
  assert.match(result.files[0].content, /<title>New Title<\/title>/);
  assert.ok(result.files[0].content.includes("<p>Keep me.</p>"), "unrelated content is preserved");
  assert.deepEqual(before, original, "the caller's files are not mutated");

  assert.equal(localPosts(calls).length, 1, "Auto edit goes to the local model");
  assert.equal(localPosts(calls)[0].body.model, "qwen2.5-coder:3b");
  assert.equal(hostedPosts(calls).length, 0, "Auto edit never falls through to a hosted provider");

  // Files and references are untrusted data in user messages, never system text.
  const messages = localPosts(calls)[0].body.messages;
  assert.equal(messages[0].role, "system");
  assert.doesNotMatch(messages[0].content, /Old Title|Keep me/);
  assert.ok(messages.some((m) => m.role === "user" && m.content.includes("Old Title")));
});

test("several edits across files apply against the originals", async (t) => {
  const { state } = stubProviders(t);
  state.localQueue = [edits([
    { file: "style.css", find: "#b45309", replace: "#0f766e" },
    { file: "index.html", find: "<h1>Welcome</h1>", replace: "<h1>Hello there</h1>" },
  ])];
  const result = await codingAgent({
    prompt: "Restyle and re-heading",
    model: "local:my-coder",
    baseFiles: before,
  });
  assert.equal(result.artifacts[0].modelUsed, "local:my-coder");
  assert.match(result.artifacts[0].files[0].content, /<h1>Hello there<\/h1>/);
  assert.ok(result.artifacts[0].files[1].content.includes("#0f766e"));
  assert.deepEqual(result.artifacts[0].files[2], before[2]);
});

test("replacement text is literal: $-patterns are never expanded", async (t) => {
  const { state } = stubProviders(t);
  state.localQueue = [edits([
    { file: "index.html", find: "<h1>Welcome</h1>", replace: "<h1>$& $1 $$ $' Changed</h1>" },
  ])];
  const result = await codingAgent({ prompt: "Change heading", model: "auto", baseFiles: before });
  assert.ok(
    result.artifacts[0].files[0].content.includes("<h1>$& $1 $$ $' Changed</h1>"),
    "the replacement lands verbatim",
  );
});

test("an explicit hosted Muse edit sends source only to OpenRouter at a zero price cap", async (t) => {
  withEnv(t, { NEXUS_OPENROUTER_CHAT_KEY: "or-secret" });
  delete process.env.OPENROUTER_API_KEY;
  const { calls, state } = stubProviders(t);
  state.hostedQueue = [edits([
    { file: "style.css", find: "#b45309", replace: "#075985" },
  ])];

  const edited = await codingAgent({
    prompt: "Make the accent sky blue",
    model: "muse-ember-free",
    baseFiles: before,
    extractedText: "Acme studio notes: keep the sky palette.",
  });

  const result = edited.artifacts[0];
  assert.equal(result.modelUsed, "muse-ember-free");
  assert.deepEqual(result.files[0], before[0]);
  assert.deepEqual(result.files[2], before[2]);
  assert.ok(result.files[1].content.includes("#075985"));

  assert.equal(hostedPosts(calls).length, 1);
  assert.equal(hostedPosts(calls)[0].url, OPENROUTER);
  assert.equal(hostedPosts(calls)[0].body.model, "meta/muse-ember-1.1:free");
  assert.deepEqual(hostedPosts(calls)[0].body.provider, { max_price: { prompt: 0, completion: 0 } });
  assert.equal(localPosts(calls).length, 0, "an explicit hosted edit is never replaced by the local model");

  // Source and the attached reference travel as user data, not system text.
  const messages = hostedPosts(calls)[0].body.messages;
  assert.equal(messages[0].role, "system");
  assert.doesNotMatch(messages[0].content, /Old Title|Acme studio/);
  assert.ok(messages.some((m) => m.role === "user" && m.content.includes("Acme studio notes")));
  assert.ok(messages.some((m) => m.role === "user" && m.content.includes("Old Title")));
});

test("selected workspace context and LOCAL_ONLY_MODE force edits to stay local", async (t) => {
  withEnv(t, { NEXUS_OPENROUTER_CHAT_KEY: "or-secret", GEMINI_API_KEY: "g" });
  const { calls, state } = stubProviders(t);
  state.localQueue = [edits([{ file: "index.html", find: "Welcome", replace: "Hi" }])];

  const withSkills = await codingAgent({
    prompt: "Greet the visitor",
    model: "muse-ember-free",
    baseFiles: before,
    workspaceContext: { skills: [{ name: "Tone", body: "Warm and short" }] },
  });
  assert.equal(withSkills.artifacts[0].modelUsed, "local:qwen2.5-coder:3b");

  process.env.LOCAL_ONLY_MODE = "true";
  state.localQueue = [edits([{ file: "index.html", find: "Welcome", replace: "Hey" }])];
  const localOnly = await codingAgent({
    prompt: "Greet the visitor",
    model: "gemini-4-carbon",
    baseFiles: before,
  });
  assert.equal(localOnly.artifacts[0].modelUsed, "local:qwen2.5-coder:3b");
  assert.match(localOnly.artifacts[0].files[0].content, /<h1>Hey<\/h1>/);

  assert.equal(hostedPosts(calls).length, 0, "forced-local edits never reach a hosted provider");
  assert.equal(localPosts(calls).length, 2);
  const withContext = localPosts(calls)[0].body.messages;
  assert.ok(
    withContext.some((m) => m.role === "user" && m.content.includes("Warm and short")),
    "selected skill text reaches the local model as data",
  );
});

test("a failing local model fails the edit without any hosted fallback", async (t) => {
  const { calls, state } = stubProviders(t);
  state.localStatus = 503;
  await assert.rejects(
    codingAgent({ prompt: "Change title", model: "auto", baseFiles: before }),
    { code: "LOCAL_MODEL_NOT_RUNNING" },
  );
  assert.deepEqual(localPosts(calls).map((c) => c.url), [OLLAMA_NATIVE]);
  assert.equal(hostedPosts(calls).length, 0);
});

test("a failing explicit hosted model fails the edit without any local fallback", async (t) => {
  withEnv(t, { NEXUS_OPENROUTER_CHAT_KEY: "or-secret" });
  const { calls, state } = stubProviders(t);
  state.hostedStatus = 503;
  await assert.rejects(
    codingAgent({ prompt: "Change title", model: "nemotron-ultra-free", baseFiles: before }),
    { code: "MODEL_UNAVAILABLE" },
  );
  assert.deepEqual(hostedPosts(calls).map((c) => c.url), [OPENROUTER]);
  assert.equal(localPosts(calls).length, 0);
});

test("unsupported legacy models are rejected before any inference", async (t) => {
  const { calls } = stubProviders(t);
  for (const model of ["claude-sonnet-4", "groq-oss", "deepseek"]) {
    await assert.rejects(
      codingAgent({ prompt: "Change title", model, baseFiles: before }),
      (error) => {
        assert.equal(error.code, "INVALID_INPUT", model);
        assert.match(error.message, /supported|Auto|local/i, model);
        return true;
      },
    );
  }
  assert.equal(calls.length, 0, "no provider is contacted for an unsupported edit model");
});

test("overlapping, ambiguous, missing and no-op edits are all rejected", async (t) => {
  const { state } = stubProviders(t);
  const cases = [
    {
      name: "overlapping targets",
      list: [
        { file: "index.html", find: "<title>Old Title</title>", replace: "<title>A</title>" },
        { file: "index.html", find: "Old Title", replace: "B" },
      ],
      pattern: /overlap/i,
    },
    {
      name: "duplicate targets",
      list: [
        { file: "index.html", find: "<title>Old Title</title>", replace: "<title>A</title>" },
        { file: "index.html", find: "<title>Old Title</title>", replace: "<title>B</title>" },
      ],
      pattern: /overlap/i,
    },
    {
      name: "anchor that occurs more than once",
      files: [{
        name: "index.html",
        content: "<!doctype html><html><head><title>T</title></head><body><h1>Welcome</h1><p>Welcome again</p></body></html>",
      }],
      list: [{ file: "index.html", find: "Welcome", replace: "Hi" }],
      pattern: /once|multiple|ambiguous/i,
    },
    {
      name: "anchor that is absent",
      list: [{ file: "index.html", find: "<title>Missing</title>", replace: "<title>X</title>" }],
      pattern: /not found|absent|once/i,
    },
    {
      name: "no-op replacement",
      list: [{ file: "index.html", find: "<title>Old Title</title>", replace: "<title>Old Title</title>" }],
      pattern: /unchanged|no-op|same/i,
    },
    {
      name: "empty edit list",
      list: [],
      pattern: /at least one|empty|no edits/i,
    },
    {
      name: "edit for a file that is not in the site",
      files: [before[0]],
      list: [{ file: "style.css", find: "#b45309", replace: "#000000" }],
      pattern: /not part|unknown|not found/i,
    },
    {
      name: "edit for an unsupported file name",
      list: [{ file: "app.py", find: "x", replace: "y" }],
      pattern: /unsupported|not part|unknown/i,
    },
    {
      name: "edit missing its replacement",
      list: [{ file: "index.html", find: "<title>Old Title</title>" }],
      pattern: /replace/i,
    },
  ];
  for (const { name, files, list, pattern } of cases) {
    state.localQueue = [edits(list)];
    await assert.rejects(
      codingAgent({ prompt: "Edit the site", model: "auto", baseFiles: files || before }),
      (error) => {
        assert.equal(error.code, "MODEL_UNAVAILABLE", `${name}: ${error.message}`);
        assert.match(error.message, pattern, name);
        return true;
      },
      name,
    );
  }
});

test("malformed and truncated model JSON is rejected instead of partially applied", async (t) => {
  const { state } = stubProviders(t);
  for (const [name, content] of [
    ["truncated edits", "[{\"file\":\"index.html\",\"find\":\"<title>Old"],
    ["prose instead of edits", "Here is the change you asked for, applied below."],
    ["object without an edits array", JSON.stringify({ changes: [] })],
  ]) {
    state.localQueue = [content];
    await assert.rejects(
      codingAgent({ prompt: "Change title", model: "auto", baseFiles: before }),
      (error) => {
        assert.equal(error.code, "MODEL_UNAVAILABLE", name);
        assert.match(error.message, /valid|truncated|complete/i, name);
        return true;
      },
      name,
    );
  }
});

test("a local answer cut off at its output limit is rejected as truncated", async (t) => {
  const { state } = stubProviders(t);
  state.localFinish = "length";
  state.localQueue = [edits([
    { file: "index.html", find: "<title>Old Title</title>", replace: "<title>New Title</title>" },
  ])];
  await assert.rejects(
    codingAgent({ prompt: "Change title", model: "auto", baseFiles: before }),
    (error) => {
      assert.equal(error.code, "MODEL_UNAVAILABLE");
      assert.match(error.message, /output limit/i);
      return true;
    },
  );
});

test("a hosted answer cut off at its output limit is rejected, for non-OpenRouter models too", async (t) => {
  withEnv(t, { GEMINI_API_KEY: "g" });
  const { calls, state } = stubProviders(t);
  state.hostedFinish = "length";
  state.hostedQueue = [edits([
    { file: "index.html", find: "<title>Old Title</title>", replace: "<title>New Title</title>" },
  ])];
  await assert.rejects(
    codingAgent({ prompt: "Change title", model: "gemini-4-hydrogen", baseFiles: before }),
    (error) => {
      assert.equal(error.code, "MODEL_UNAVAILABLE");
      assert.match(error.message, /output limit/i);
      return true;
    },
  );
  assert.deepEqual(hostedPosts(calls).map((c) => c.url), [GEMINI]);
  assert.equal(localPosts(calls).length, 0);
});

test("incomplete, unsupported and oversized base files are rejected before inference", async (t) => {
  const { calls } = stubProviders(t);
  const cases = [
    {
      name: "missing index.html",
      files: [{ name: "style.css", content: ".hero{color:red}" }],
      pattern: /index\.html|incomplete|missing/i,
    },
    {
      name: "unterminated index.html",
      files: [{ name: "index.html", content: "<!doctype html><html><head><title>T</title></head><body><p>Hi</p>" }],
      pattern: /incomplete|complete/i,
    },
    {
      name: "page with no body content",
      files: [{ name: "index.html", content: "<!doctype html><html><head><title>T</title><style>.x{color:red}</style></head><body></body></html>" }],
      pattern: /incomplete|complete|content/i,
    },
    {
      name: "unsupported file in the site",
      files: [before[0], { name: "notes.txt", content: "hello" }],
      pattern: /unsupported/i,
    },
    {
      name: "duplicate file names",
      files: [before[0], before[0]],
      pattern: /duplicate|once/i,
    },
    {
      name: "empty base file list",
      files: [],
      pattern: /index\.html|at least|missing/i,
    },
    {
      name: "oversized site source",
      files: [{
        name: "index.html",
        content: "<!doctype html><html><head><title>Big</title></head><body><p>" + "x".repeat(200_000) + "</p></body></html>",
      }],
      pattern: /too large|oversized|size/i,
    },
  ];
  for (const { name, files, pattern } of cases) {
    await assert.rejects(
      codingAgent({ prompt: "Change title", model: "auto", baseFiles: files }),
      (error) => {
        assert.equal(error.code, "INVALID_INPUT", `${name}: ${error.message}`);
        assert.match(error.message, pattern, name);
        return true;
      },
      name,
    );
  }
  assert.equal(calls.length, 0, "invalid base files never reach a model");
});

test("an edit that would break the page is rejected and nothing is returned", async (t) => {
  const { state } = stubProviders(t);
  state.localQueue = [edits([
    { file: "index.html", find: "</html>", replace: "" },
  ])];
  await assert.rejects(
    codingAgent({ prompt: "Break the page", model: "auto", baseFiles: before }),
    (error) => {
      assert.equal(error.code, "MODEL_UNAVAILABLE");
      assert.match(error.message, /incomplete|complete/i);
      return true;
    },
  );
});

test("model JSON must be one complete edit array, with nothing before or after it", async (t) => {
  const { state } = stubProviders(t);
  const validEdit = { file: "index.html", find: "<title>Old Title</title>", replace: "<title>New Title</title>" };
  const valid = edits([validEdit]);
  const cases = [
    ["valid array followed by garbage", valid + " garbage"],
    ["valid array followed by a second partial array", valid + " [{"],
    ["valid array followed by an unmatched fence", valid + "\n```"],
    ["fenced array with garbage after the fence", "```json\n" + valid + "\n``` garbage"],
    ["prose before the array", "Here is the edit: " + valid],
    ["unmatched opening fence", "```json\n" + valid],
    ["object wrapper instead of an array", JSON.stringify({ edits: [validEdit] })],
  ];
  for (const [name, content] of cases) {
    state.localQueue = [content];
    await assert.rejects(
      codingAgent({ prompt: "Change title", model: "auto", baseFiles: before }),
      (error) => {
        assert.equal(error.code, "MODEL_UNAVAILABLE", `${name}: ${error.message}`);
        assert.match(error.message, /valid|complete/i, name);
        return true;
      },
      name,
    );
  }

  // A correctly matched fence around the one array is still accepted.
  state.localQueue = ["```json\n" + valid + "\n```"];
  const fenced = await codingAgent({ prompt: "Change title", model: "auto", baseFiles: before });
  assert.match(fenced.artifacts[0].files[0].content, /<title>New Title<\/title>/);
});

test("edits whose result breaks the input constraints are rejected as retryable invalid edits", async (t) => {
  const { state } = stubProviders(t);

  // Emptying style.css would make the very next edit impossible: the result
  // must satisfy the same constraints as the input did.
  state.localQueue = [edits([{ file: "style.css", find: before[1].content, replace: "" }])];
  await assert.rejects(
    codingAgent({ prompt: "Remove all styling", model: "auto", baseFiles: before }),
    (error) => {
      assert.equal(error.code, "MODEL_UNAVAILABLE");
      assert.equal(error.retryable, true);
      assert.match(error.message, /empty|invalid|incomplete/i);
      return true;
    },
  );

  // A result over the size bound is likewise rejected whole, not saved.
  const big = [{
    name: "index.html",
    content: "<!doctype html><html><head><title>Big</title></head><body><p>" + "x".repeat(125_000) + "</p><p>marker</p></body></html>",
  }];
  state.localQueue = [edits([{ file: "index.html", find: "marker", replace: "y".repeat(8000) }])];
  await assert.rejects(
    codingAgent({ prompt: "Expand the marker", model: "auto", baseFiles: big }),
    (error) => {
      assert.equal(error.code, "MODEL_UNAVAILABLE");
      assert.equal(error.retryable, true);
      assert.match(error.message, /too large|oversized|invalid/i);
      return true;
    },
  );
});

test("every local edit is forced through the allowlisted local Ollama endpoint", async (t) => {
  // localChat reads LOCAL_LLM_URL when its module loads, so this runs in a
  // fresh child process: with a non-loopback (cloud) Ollama URL configured,
  // forced-local edits must be refused before any model request is sent.
  for (const model of ["auto", "local:my-coder"]) {
    const script = `
      const { codingAgent } = await import(${JSON.stringify(CODING_AGENT_URL)});
      let ollamaFetches = 0;
      globalThis.fetch = async (url) => {
        if (String(url).includes("ollama.example.com")) {
          ollamaFetches += 1;
          const content = "[]";
          return Response.json({
            done: true, done_reason: "stop", message: { content },
            prompt_eval_count: 1, eval_count: 1,
            choices: [{ finish_reason: "stop", message: { content } }],
            usage: { prompt_tokens: 1, completion_tokens: 1 },
          });
        }
        if (String(url).endsWith("/serve/active")) return Response.json({ name: "cookbook-default" });
        return Response.json({ options: {} });
      };
      try {
        await codingAgent({ prompt: "Change title", model: ${JSON.stringify(model)}, baseFiles: ${JSON.stringify(before)} });
        console.log(JSON.stringify({ code: "UNEXPECTED_SUCCESS", ollamaFetches }));
      } catch (error) {
        console.log(JSON.stringify({ code: error.code, ollamaFetches }));
      }
    `;
    const env = {
      ...process.env,
      LOCAL_LLM_URL: "https://ollama.example.com/v1",
      LOCAL_ONLY_MODE: "",
      NEXUS_PREFER_LOCAL: "",
    };
    for (const key of ["GROQ_API_KEY", "MISTRAL_API_KEY", "OPENROUTER_API_KEY", "GEMINI_API_KEY",
      "NEXUS_MISTRAL_CHAT_KEY", "NEXUS_OPENROUTER_CHAT_KEY"]) {
      delete env[key];
    }
    const child = spawnSync(process.execPath, ["--input-type=module", "-e", script], {
      encoding: "utf8", env, timeout: 60_000,
    });
    assert.equal(child.status, 0, `${model}: child failed: ${child.stderr}`);
    const seen = JSON.parse(child.stdout.trim().split("\n").at(-1));
    assert.equal(seen.code, "LOCAL_MODEL_NOT_RUNNING", model);
    assert.equal(seen.ollamaFetches, 0, `${model} must not send the site to a non-local Ollama URL`);
  }
});

test("local edits use native Ollama /api/chat with truncate:false, bounded context, and ledger usage", async (t) => {
  const { calls, state } = stubProviders(t);
  state.localQueue = [edits([
    { file: "index.html", find: "<title>Old Title</title>", replace: "<title>New Title</title>" },
  ])];
  const usageBefore = ledgerSummary().grand;

  const edited = await codingAgent({ prompt: "Change the title", model: "auto", baseFiles: before });
  assert.match(edited.artifacts[0].files[0].content, /<title>New Title<\/title>/);
  assert.equal(edited.artifacts[0].modelUsed, "local:qwen2.5-coder:3b");

  // The OpenAI-compatible endpoint truncates prompts to the server's small
  // default context even with num_ctx set; edits must never use it.
  assert.equal(ollamaPosts(calls).length, 0, "edits never use /v1/chat/completions");
  assert.equal(nativePosts(calls).length, 1);
  const { body } = nativePosts(calls)[0];
  assert.equal(body.stream, false);
  assert.equal(body.truncate, false, "an over-long prompt must fail, never be silently truncated");
  assert.equal(body.options.num_ctx, 16384);
  assert.equal(body.options.num_predict, 4096);
  assert.equal(body.options.temperature, 0.2);
  assert.equal(body.max_tokens, undefined, "native body shape, not the OpenAI one");
  assert.equal(body.model, "qwen2.5-coder:3b");

  // Native prompt_eval_count/eval_count reach the ledger as usage, which
  // only happens if they are translated inside the track callback.
  const usageAfter = ledgerSummary().grand;
  assert.equal(usageAfter.inTok - usageBefore.inTok, state.nativePromptTokens);
  assert.equal(usageAfter.outTok - usageBefore.outTok, state.nativeEvalTokens);
});

test("a larger configured local context is respected up to the 32768 bound", async (t) => {
  const { calls, state } = stubProviders(t);
  state.localQueue = [edits([{ file: "index.html", find: "Welcome", replace: "Hi" }])];

  // Distinct model names: Cookbook options are cached per model for 60s.
  const cases = [
    ["local:ctx-respected", { num_ctx: 20000 }, 20000],
    ["local:ctx-capped", { num_ctx: 999999 }, 32768],
    ["local:ctx-floored", { num_ctx: 4096 }, 16384],
  ];
  for (const [model, options, expected] of cases) {
    state.cookbookOptions = options;
    await codingAgent({ prompt: "Greet", model, baseFiles: before });
    assert.equal(nativePosts(calls).at(-1).body.options.num_ctx, expected, model);
  }
});

test("a native 400 context overflow is a safe INVALID_INPUT: no provider text, no retry, no fallback", async (t) => {
  const { calls, state } = stubProviders(t);
  state.localStatus = 400;

  await assert.rejects(
    codingAgent({ prompt: "Change title", model: "auto", baseFiles: before }),
    (error) => {
      assert.equal(error.code, "INVALID_INPUT");
      assert.match(error.message, /context|too large/i);
      assert.doesNotMatch(error.message, /SECRET_PROVIDER_DETAIL/);
      return true;
    },
  );

  assert.equal(nativePosts(calls).length, 1, "exactly one attempt: no retries");
  assert.equal(ollamaPosts(calls).length, 0);
  assert.equal(hostedPosts(calls).length, 0, "no fallback after a local overflow");
  assert.doesNotMatch(
    JSON.stringify(ledgerSummary().recent),
    /SECRET_PROVIDER_DETAIL/,
    "provider error text never reaches the ledger (logs)",
  );
});

test("without baseFiles, codingAgent keeps its normal generation behaviour", async (t) => {
  const { calls, state } = stubProviders(t);
  const html = "<html><body><main>" + "A generated page. ".repeat(20) + "</main></body></html>";
  state.localQueue = ["```html\n" + html + "\n```"];
  const built = await codingAgent({ prompt: "Build a page", model: "local:my-coder" });
  assert.equal(built.artifacts[0].files[0].content, html);
  assert.equal(ollamaPosts(calls).length, 1, "ordinary generation keeps the OpenAI-compatible endpoint");
  assert.equal(nativePosts(calls).length, 0, "ordinary generation does not use the native edit endpoint");
});
