import { test } from "node:test";
import assert from "node:assert/strict";
import {
  HOSTED_KEY_ENV_VARS,
  PREVIEW_NO_HOSTED_KEYS_ENV,
  applyPreviewModelKeys,
  hostedKeysDisabled,
  previewDataDirName,
  previewPort,
  scrubPreviewEnv,
} from "./workspace-preview-env.mjs";

test("preview port defaults to 5174 and honours a valid PREVIEW_PORT override", () => {
  assert.equal(previewPort({}), 5174);
  assert.equal(previewPort({ PREVIEW_PORT: "5177" }), 5177);
  assert.equal(previewPort({ PREVIEW_PORT: " 5177 " }), 5177);
});

test("preview port falls back to 5174 for invalid overrides", () => {
  for (const value of ["", "abc", "0", "-1", "65536", "5177.5", "5177x"]) {
    assert.equal(previewPort({ PREVIEW_PORT: value }), 5174, JSON.stringify(value));
  }
});

test("non-default preview ports get a port-suffixed data directory, the default keeps its name", () => {
  assert.equal(previewDataDirName(5174), "workspace-preview-data");
  assert.equal(previewDataDirName(5177), "workspace-preview-data-5177");
  assert.notEqual(previewDataDirName(5177), previewDataDirName(5174), "simultaneous previews must not share one data directory");
});

test("scrub clears inherited provider keys including both dedicated chat keys", () => {
  const env = {
    PATH: "keep",
    PREVIEW_PORT: "5177",
    NEXUS_OPENROUTER_CHAT_KEY: "inherited-secret",
    NEXUS_MISTRAL_CHAT_KEY: "inherited-mistral-secret",
    OPENROUTER_API_KEY: "legacy-secret",
    GROQ_API_KEY: "groq-secret",
    GEMINI_API_KEY: "gemini-secret",
    MISTRAL_API_KEY: "mistral-secret",
    TAVILY_API_KEY: "tavily-secret",
    AWS_BEARER_TOKEN_BEDROCK: "aws-secret",
    OPENCODE_ZEN_API_KEY: "zen-secret",
    REDIS_URL: "redis://secret",
    NEXUS_MCP_EXAMPLE_TOKEN: "mcp-secret",
    JWT_SECRET: "jwt-secret",
  };
  scrubPreviewEnv(env);
  assert.equal(env.NEXUS_OPENROUTER_CHAT_KEY, undefined, "inherited dedicated key must be cleared before loading");
  assert.equal(env.NEXUS_MISTRAL_CHAT_KEY, undefined, "inherited Mistral chat key must be cleared before loading");
  assert.equal(env.OPENROUTER_API_KEY, undefined);
  assert.equal(env.GEMINI_API_KEY, undefined);
  assert.equal(env.PATH, "keep");
  assert.equal(env.PREVIEW_PORT, "5177", "port override survives the scrub");
});

test("preview loads only the dedicated OpenRouter chat key from the agent env file", () => {
  const env = {};
  applyPreviewModelKeys({
    GEMINI_API_KEY: " gemini-secret ",
    MISTRAL_API_KEY: " mistral-secret ",
    NEXUS_OPENROUTER_CHAT_KEY: " dedicated-secret ",
    OPENROUTER_API_KEY: "legacy-secret",
  }, env);
  assert.equal(env.GEMINI_API_KEY, "gemini-secret");
  assert.equal(env.NEXUS_MISTRAL_CHAT_KEY, "mistral-secret");
  assert.equal(env.NEXUS_OPENROUTER_CHAT_KEY, "dedicated-secret");
  assert.equal(env.OPENROUTER_API_KEY, undefined, "legacy paid key must never be loaded into the preview");
  assert.equal(env.MISTRAL_API_KEY, undefined, "preview passes Mistral as the menu-only key");
});

test("the no-hosted-keys flag is opt-in only, so normal previews still load keys", () => {
  assert.equal(hostedKeysDisabled({}), false);
  assert.equal(hostedKeysDisabled({ [PREVIEW_NO_HOSTED_KEYS_ENV]: "0" }), false);
  assert.equal(hostedKeysDisabled({ [PREVIEW_NO_HOSTED_KEYS_ENV]: "false" }), false);
  assert.equal(hostedKeysDisabled({ [PREVIEW_NO_HOSTED_KEYS_ENV]: "1" }), true);
  assert.equal(hostedKeysDisabled({ [PREVIEW_NO_HOSTED_KEYS_ENV]: "true" }), true);
  assert.equal(hostedKeysDisabled({ [PREVIEW_NO_HOSTED_KEYS_ENV]: " TRUE " }), true);
});

test("the hosted key list covers every provider key a child preview must not inherit", () => {
  for (const name of [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "NEXUS_MISTRAL_CHAT_KEY",
    "OPENROUTER_API_KEY",
    "NEXUS_OPENROUTER_CHAT_KEY",
    "GROQ_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
  ]) {
    assert.ok(HOSTED_KEY_ENV_VARS.includes(name), name);
  }
});

test("preview does not resurrect a blank dedicated key or the legacy key", () => {
  const env = {};
  applyPreviewModelKeys({ NEXUS_OPENROUTER_CHAT_KEY: "   ", OPENROUTER_API_KEY: "legacy-secret" }, env);
  assert.equal(env.NEXUS_OPENROUTER_CHAT_KEY, undefined);
  assert.equal(env.OPENROUTER_API_KEY, undefined);
});
