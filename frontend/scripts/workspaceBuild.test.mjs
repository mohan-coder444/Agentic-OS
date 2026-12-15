import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import reducer, {
  addBuild,
  applySavedBuild,
  cacheBuild,
  cacheBuildVersion,
  removeBuild,
  setActiveBuildId,
  setBuilds,
} from "../src/slices/builderSlice.js";
import {
  assessRefreshedHead,
  buildAgentRequestBody,
  classifyEditModel,
  createBuildAttempt,
  destroyedSelectionFor,
  draftCandidateRows,
  draftFilesEqual,
  findAdoptableDraft,
  headCheckFailureState,
  headVersionOf,
  hostedTransferNotice,
  isAmbiguousEditFailure,
  isBuildConflict,
  isEphemeralBuildId,
  isLatestView,
  isSavedBuildId,
  isStaleBuildAttempt,
  planRefreshRestore,
  readBuildFocus,
  readSelectedBuildId,
  restoreFailureText,
  restoreNeedsReload,
  retryNeedsHeadCheck,
  shouldFetchHeadDetail,
  unsupportedEditNotice,
  validateBuildSubmission,
  versionSummariesOf,
  writeBuildFocus,
  writeSelectedBuildId,
} from "../src/websiteBuild.js";

const ID_A = "a".repeat(24);
const ID_B = "b".repeat(24);
const files = (text) => [{ name: "index.html", content: `<html><body>${text}</body></html>` }];
const detail = (over = {}) => ({
  _id: ID_A,
  title: "Hero site",
  version: 1,
  prompt: "make a hero",
  modelUsed: "auto",
  files: files("one"),
  createdAt: "2026-12-15T00:00:00.000Z",
  updatedAt: "2026-12-15T00:00:00.000Z",
  versions: [{ version: 1, prompt: "make a hero", modelUsed: "auto", updatedAt: "2026-12-15T00:00:00.000Z" }],
  ...over,
});

const MODELS = [
  { id: "auto", label: "Auto", provider: "auto", modelId: "auto" },
  { id: "claude-sonnet-4", label: "Claude Sonnet 4", provider: "bedrock", modelId: "eu.anthropic.claude-sonnet-4-20250514-v1:0" },
  { id: "deepseek", label: "DeepSeek (OpenRouter)", provider: "openrouter", modelId: "deepseek/deepseek-chat" },
  { id: "groq-oss", label: "Groq gpt-oss-20b", provider: "groq", modelId: "openai/gpt-oss-20b" },
  { id: "local", label: "Local (Cookbook)", provider: "local", modelId: "local" },
  { id: "local:qwen2.5-coder:3b", label: "Local: qwen2.5-coder:3b", provider: "local", modelId: "local:qwen2.5-coder:3b" },
  { id: "muse-ember-free", label: "Muse Ember 1.1 (free)", provider: "openrouter", modelId: "muse-ember-free" },
  { id: "gemini-4-carbon", label: "Gemini 4 Carbon", provider: "gemini", modelId: "gemini-4-carbon" },
];
const CHAT_MODELS = [
  { id: "muse-ember-free", label: "Muse Ember 1.1 (free)", provider: "openrouter" },
  { id: "gemini-4-carbon", label: "Gemini 4 Carbon", provider: "gemini" },
];

// ---------- builderSlice: one sidebar row per website ----------

test("an update keeps exactly one sidebar row and advances the cached head", () => {
  let state = reducer(undefined, addBuild(detail()));
  assert.equal(state.builds.length, 1);
  assert.equal(state.activeBuildId, ID_A);

  const v2 = detail({ version: 2, files: files("two"), prompt: "change the hero title" });
  state = reducer(state, applySavedBuild(v2));
  assert.equal(state.builds.length, 1);
  assert.equal(state.builds[0].version, 2);
  assert.equal(state.buildsById[ID_A].version, 2);
  assert.equal(state.buildsById[ID_A].files[0].content.includes("two"), true);
  // List rows carry no source (wire contract: GET /builds rows omit files).
  assert.equal(state.builds[0].files, undefined);
});

test("applySavedBuild never steals the current selection", () => {
  let state = reducer(undefined, addBuild(detail({ _id: ID_B, title: "Other" })));
  state = reducer(state, setActiveBuildId(ID_B));
  state = reducer(state, applySavedBuild(detail({ version: 2 })));
  assert.equal(state.activeBuildId, ID_B);
  assert.equal(state.builds.length, 2);
});

test("duplicate saves of the same website replace the row in place", () => {
  let state = reducer(undefined, addBuild(detail()));
  state = reducer(state, addBuild(detail({ title: "Hero site (again)" })));
  assert.equal(state.builds.length, 1);
});

test("setActiveBuildId bumps the selection epoch even when the value is unchanged", () => {
  // New build clicked while already blank must still invalidate in-flight work,
  // which the epoch (not the id) records.
  let state = reducer(undefined, setActiveBuildId(null));
  const afterFirst = state.selectionEpoch;
  state = reducer(state, setActiveBuildId(null));
  assert.equal(state.selectionEpoch, afterFirst + 1);
  state = reducer(state, setActiveBuildId(ID_A));
  state = reducer(state, setActiveBuildId(ID_A));
  assert.equal(state.selectionEpoch, afterFirst + 3);
});

test("viewing an older snapshot does not clobber the latest cached head", () => {
  let state = reducer(undefined, addBuild(detail({ version: 2, files: files("two") })));
  const older = detail({ version: 1, files: files("one") });
  state = reducer(state, cacheBuildVersion(older));
  assert.equal(state.buildsById[ID_A].version, 2);
  assert.equal(state.buildsById[ID_A].files[0].content.includes("two"), true);
  assert.equal(state.versionsById[ID_A][1].files[0].content.includes("one"), true);
});

test("removing a website drops its cache, snapshots and selection", () => {
  let state = reducer(undefined, addBuild(detail()));
  state = reducer(state, cacheBuildVersion(detail({ files: files("old") })));
  state = reducer(state, removeBuild(ID_A));
  assert.equal(state.builds.length, 0);
  assert.equal(state.activeBuildId, null);
  assert.deepEqual(state.buildsById, {});
  assert.equal(state.versionsById[ID_A], undefined);
});

test("cacheBuild stores a fetched latest detail without touching the list row", () => {
  let state = reducer(undefined, setBuilds([{ _id: ID_A, title: "Hero site", version: 3 }]));
  state = reducer(state, cacheBuild(detail({ version: 3 })));
  assert.equal(state.buildsById[ID_A].version, 3);
  assert.equal(state.builds[0].version, 3);
});

// ---------- owner-keyed selection storage (id only, never source) ----------

function fakeStorage() {
  const map = new Map();
  return {
    map,
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  };
}

test("the remembered selection is keyed by account and origin and holds only the id", () => {
  const storage = fakeStorage();
  writeSelectedBuildId(storage, "user-1", ID_A, "https://nexus.example");
  assert.equal(readSelectedBuildId(storage, "user-1", "https://nexus.example"), ID_A);
  assert.equal(readSelectedBuildId(storage, "user-2", "https://nexus.example"), null);
  assert.equal(readSelectedBuildId(storage, "user-1", "http://localhost:5173"), null);
  for (const value of storage.map.values()) assert.equal(value, ID_A);
});

test("writing null or an ephemeral draft clears the remembered selection", () => {
  const storage = fakeStorage();
  writeSelectedBuildId(storage, "user-1", ID_A, "https://nexus.example");
  writeSelectedBuildId(storage, "user-1", null, "https://nexus.example");
  assert.equal(readSelectedBuildId(storage, "user-1", "https://nexus.example"), null);
  writeSelectedBuildId(storage, "user-1", ID_A, "https://nexus.example");
  writeSelectedBuildId(storage, "user-1", "local-123", "https://nexus.example");
  assert.equal(readSelectedBuildId(storage, "user-1", "https://nexus.example"), null);
});

test("garbage in storage never becomes a selection, and broken storage is inert", () => {
  const storage = fakeStorage();
  storage.setItem(storage.map.keys().next().value ?? "x", "local-999");
  writeSelectedBuildId(storage, "user-1", "not a real id!!", "https://nexus.example");
  assert.equal(readSelectedBuildId(storage, "user-1", "https://nexus.example"), null);
  const broken = {
    getItem: () => { throw new Error("denied"); },
    setItem: () => { throw new Error("denied"); },
    removeItem: () => { throw new Error("denied"); },
  };
  assert.equal(readSelectedBuildId(broken, "user-1", "https://nexus.example"), null);
  assert.doesNotThrow(() => writeSelectedBuildId(broken, "user-1", ID_A, "https://nexus.example"));
  assert.equal(readSelectedBuildId(null, "user-1", "https://nexus.example"), null);
});

test("refresh restore reopens the saved site and the Build view only with tab focus", () => {
  const builds = [{ _id: ID_A, version: 2 }];
  assert.deepEqual(planRefreshRestore({ builds, storedId: ID_A, hadBuildFocus: true }), {
    buildId: ID_A,
    view: "build",
  });
  // No Build focus in this tab: restore the selection silently, do not hijack Chat.
  assert.deepEqual(planRefreshRestore({ builds, storedId: ID_A, hadBuildFocus: false }), {
    buildId: ID_A,
    view: null,
  });
  // Missing/foreign/deleted sites never become implicit edits.
  assert.deepEqual(planRefreshRestore({ builds, storedId: ID_B, hadBuildFocus: true }), {
    buildId: null,
    view: null,
  });
  assert.deepEqual(planRefreshRestore({ builds, storedId: "local-1", hadBuildFocus: true }), {
    buildId: null,
    view: null,
  });
});

test("the tab-focus flag round-trips per account", () => {
  const storage = fakeStorage();
  writeBuildFocus(storage, "user-1", true, "https://nexus.example");
  assert.equal(readBuildFocus(storage, "user-1", "https://nexus.example"), true);
  assert.equal(readBuildFocus(storage, "user-2", "https://nexus.example"), false);
  writeBuildFocus(storage, "user-1", false, "https://nexus.example");
  assert.equal(readBuildFocus(storage, "user-1", "https://nexus.example"), false);
});

test("saved and ephemeral ids are distinguished", () => {
  assert.equal(isSavedBuildId(ID_A), true);
  assert.equal(isSavedBuildId("local-1"), false);
  assert.equal(isSavedBuildId(""), false);
  assert.equal(isSavedBuildId(null), false);
  assert.equal(isEphemeralBuildId("local-1"), true);
  assert.equal(isEphemeralBuildId(ID_A), false);
});

// ---------- head vs viewed version ----------

test("the head version comes from the latest detail, then the list row, legacy reads as 1", () => {
  assert.equal(headVersionOf(detail({ version: 4 }), { version: 9 }), 4);
  assert.equal(headVersionOf({ files: [] }, { version: 3 }), 3);
  assert.equal(headVersionOf({ files: [] }, null), 1);
  assert.equal(headVersionOf(null, undefined), 1);
});

test("view-version and head-version are distinct", () => {
  assert.equal(isLatestView(null, 3), true);
  assert.equal(isLatestView(3, 3), true);
  assert.equal(isLatestView(2, 3), false);
});

test("version summaries always include the head", () => {
  const summaries = versionSummariesOf(detail({ version: 2 }), 2);
  assert.deepEqual(summaries.map((s) => s.version), [1, 2]);
  assert.deepEqual(versionSummariesOf(null, 5).map((s) => s.version), [5]);
});

// ---------- edit model support and hosted transfer ----------

test("auto and local choices edit locally without sending source anywhere", () => {
  for (const id of ["auto", "local", "local:qwen2.5-coder:3b"]) {
    const c = classifyEditModel(id, { models: MODELS, chatModels: CHAT_MODELS });
    assert.equal(c.kind, "local", id);
    assert.equal(c.sendsSource, false, id);
    assert.equal(hostedTransferNotice(c), null, id);
  }
});

test("an explicit hosted chat model is the only choice that sends site source", () => {
  const c = classifyEditModel("muse-ember-free", { models: MODELS, chatModels: CHAT_MODELS });
  assert.equal(c.kind, "hosted");
  assert.equal(c.sendsSource, true);
  assert.match(hostedTransferNotice(c), /Muse Ember 1\.1 \(free\)/);
  assert.match(hostedTransferNotice(c), /website source/);
  assert.match(hostedTransferNotice(c), /sent/i);
});

test("a keyed hosted model from the coding list is hosted even before chatModels load", () => {
  const c = classifyEditModel("gemini-4-carbon", { models: MODELS, chatModels: [] });
  assert.equal(c.kind, "hosted");
});

test("legacy provider choices are unsupported for edits and named as such", () => {
  for (const id of ["claude-sonnet-4", "deepseek", "groq-oss"]) {
    const c = classifyEditModel(id, { models: MODELS, chatModels: CHAT_MODELS });
    assert.equal(c.kind, "unsupported", id);
    const notice = unsupportedEditNotice(c, { models: MODELS, chatModels: CHAT_MODELS });
    assert.match(notice, /cannot edit a saved website/);
    assert.match(notice, /Auto/);
    assert.match(notice, /Muse Ember/);
  }
});

test("selected workspace context forces local edits for every model", () => {
  const hosted = classifyEditModel("muse-ember-free", {
    models: MODELS,
    chatModels: CHAT_MODELS,
    hasWorkspaceContext: true,
  });
  assert.equal(hosted.kind, "local");
  assert.equal(hosted.sendsSource, false);
  const legacy = classifyEditModel("claude-sonnet-4", {
    models: MODELS,
    chatModels: CHAT_MODELS,
    hasWorkspaceContext: true,
  });
  assert.equal(legacy.kind, "local");
});

// ---------- attempts: one shared generation/retry path ----------

test("a create attempt posts no build pairing; an edit attempt pairs id and head", () => {
  const create = buildAgentRequestBody(createBuildAttempt({
    kind: "create", prompt: "make it", model: "auto", extractedText: "doc text", fileName: "deck.pptx",
  }));
  assert.equal(create.agent, "coding");
  assert.equal(create.buildId, undefined);
  assert.equal(create.expectedVersion, undefined);
  assert.equal(create.conversationId, undefined);
  assert.equal(create.extractedText, "doc text");
  assert.equal(create.retry, undefined);

  const edit = buildAgentRequestBody(createBuildAttempt({
    kind: "edit", prompt: "change the hero", model: "auto", buildId: ID_A, expectedVersion: 2,
  }));
  assert.equal(edit.buildId, ID_A);
  assert.equal(edit.expectedVersion, 2);
  assert.equal("files" in edit, false);
});

test("retry preserves the original prompt, model, context and reference", () => {
  const ctx = { skills: [{ name: "Format", body: "Keep it short." }] };
  const attempt = createBuildAttempt({
    kind: "edit", buildId: ID_A, expectedVersion: 2, prompt: "change the hero",
    model: "local", workspaceContext: ctx, extractedText: "ref", fileName: "a.pdf", stored: true,
  });
  const body = buildAgentRequestBody(attempt);
  assert.equal(body.prompt, "change the hero");
  assert.equal(body.model, "local");
  assert.equal(body.workspaceContext, ctx);
  assert.equal(body.extractedText, "ref");
  assert.equal(body.retry, true);
});

test("submission validation blocks drafts, older views and unsupported edit models", () => {
  const hosted = classifyEditModel("muse-ember-free", { models: MODELS, chatModels: CHAT_MODELS });
  const unsupported = classifyEditModel("deepseek", { models: MODELS, chatModels: CHAT_MODELS });
  assert.equal(validateBuildSubmission({ kind: "create", classification: hosted }), null);
  assert.match(
    validateBuildSubmission({ kind: "edit", draftActive: true, latestView: true, classification: hosted }),
    /unsaved/i,
  );
  assert.match(
    validateBuildSubmission({ kind: "edit", draftActive: false, latestView: false, classification: hosted }),
    /latest version/i,
  );
  assert.match(
    validateBuildSubmission({
      kind: "edit", draftActive: false, latestView: true, classification: unsupported,
      supportedLabels: ["Auto (edits locally)", "Muse Ember 1.1 (free)"],
    }),
    /cannot edit a saved website/,
  );
  assert.equal(
    validateBuildSubmission({ kind: "edit", draftActive: false, latestView: true, classification: hosted }),
    null,
  );
});

// ---------- stale-result guards ----------

test("a result is stale after switching sites, accounts or starting over", () => {
  const attempt = createBuildAttempt({
    kind: "edit", token: 7, ownerId: "user-1", epoch: 3,
    buildId: ID_A, expectedVersion: 2, selectionAtStart: ID_A, prompt: "x",
  });
  const current = {
    currentToken: 7, currentOwnerId: "user-1", currentActiveBuildId: ID_A, currentEpoch: 3,
  };
  assert.equal(isStaleBuildAttempt(attempt, current), false);
  assert.equal(isStaleBuildAttempt(attempt, { ...current, currentToken: 8 }), true);
  assert.equal(isStaleBuildAttempt(attempt, { ...current, currentOwnerId: "user-2" }), true);
  assert.equal(isStaleBuildAttempt(attempt, { ...current, currentActiveBuildId: ID_B }), true);
  assert.equal(isStaleBuildAttempt(attempt, { ...current, currentActiveBuildId: null }), true);
});

test("New build while already blank still invalidates a create in flight", () => {
  const attempt = createBuildAttempt({
    kind: "create", token: 1, ownerId: "user-1", epoch: 5, selectionAtStart: null, prompt: "x",
  });
  const stillBlank = {
    currentToken: 1, currentOwnerId: "user-1", currentActiveBuildId: null, currentEpoch: 6,
  };
  assert.equal(isStaleBuildAttempt(attempt, stillBlank), true);
  assert.equal(
    isStaleBuildAttempt(attempt, { ...stillBlank, currentEpoch: 5 }),
    false,
  );
});

test("destroyedSelectionFor names the selection a delete must clear by id", () => {
  // Regression pin for the helper's shape: it reports the deleted site's id so
  // callers can clear a remembered selection for exactly that site.
  assert.equal(destroyedSelectionFor(ID_A), ID_A);
  assert.equal(destroyedSelectionFor("local-1"), "local-1");
  assert.equal(destroyedSelectionFor(null), null);
});

// ---------- ambiguous retries check the head first ----------

test("timeouts and gateway faults on an edit are ambiguous; refusals are not", () => {
  assert.equal(isAmbiguousEditFailure({ status: 0, code: null }), true);
  assert.equal(isAmbiguousEditFailure({ status: 503, code: "SERVICE_UNAVAILABLE" }), true);
  assert.equal(isAmbiguousEditFailure({ status: 504, code: null }), true);
  assert.equal(isAmbiguousEditFailure({ status: 400, code: "INVALID_INPUT" }), false);
  assert.equal(isAmbiguousEditFailure({ status: 409, code: "BUILD_CONFLICT" }), false);
});

test("only an ambiguous edit retry must re-check the head", () => {
  const ambiguous = createBuildAttempt({
    kind: "edit", buildId: ID_A, expectedVersion: 2, prompt: "x", checkHeadBeforeRetry: true,
  });
  const plain = createBuildAttempt({
    kind: "edit", buildId: ID_A, expectedVersion: 2, prompt: "x",
  });
  const create = createBuildAttempt({ kind: "create", prompt: "x", checkHeadBeforeRetry: true });
  assert.equal(retryNeedsHeadCheck(ambiguous), true);
  assert.equal(retryNeedsHeadCheck(plain), false);
  assert.equal(retryNeedsHeadCheck(create), false);
});

test("a refreshed head decides retry vs advanced vs conflict", () => {
  assert.equal(assessRefreshedHead({ expectedVersion: 2, fetchedVersion: 2 }).action, "retry");
  assert.equal(assessRefreshedHead({ expectedVersion: 2, fetchedVersion: 3 }).action, "advanced");
  assert.equal(assessRefreshedHead({ expectedVersion: 3, fetchedVersion: 2 }).action, "conflict");
  assert.equal(assessRefreshedHead({ expectedVersion: 2, fetchedVersion: null }).action, "conflict");
});

test("build conflicts are recognised from the wire error shape", () => {
  assert.equal(isBuildConflict({ status: 409, code: "BUILD_CONFLICT" }), true);
  assert.equal(isBuildConflict({ status: 409, code: null }), true);
  assert.equal(isBuildConflict({ status: 503, code: "SERVICE_UNAVAILABLE" }), false);
});

// ---------- restore failures: ambiguous ones must offer a reload ----------

test("an ambiguous restore failure may have landed, so it requires a reload", () => {
  for (const info of [
    { status: 0, code: null, text: "Network Error" },
    { status: 502, code: null, text: "bad gateway" },
    { status: 503, code: "SERVICE_UNAVAILABLE", text: "unavailable" },
    { status: 504, code: null, text: "timed out" },
  ]) {
    assert.equal(restoreNeedsReload(info), true, JSON.stringify(info));
    const text = restoreFailureText(info);
    assert.match(text, /may have been saved/, JSON.stringify(info));
    assert.match(text, /Reload the latest version before trying again/, JSON.stringify(info));
  }
});

test("conflicts and missing sites still require a reload after a failed restore", () => {
  const conflict = { status: 409, code: "BUILD_CONFLICT", text: "changed" };
  assert.equal(restoreNeedsReload(conflict), true);
  assert.match(restoreFailureText(conflict), /has changed since you loaded it/);
  assert.match(restoreFailureText(conflict), /Reload the latest version/);
  assert.equal(restoreNeedsReload({ status: 404, code: "NOT_FOUND", text: "gone" }), true);
});

test("a plain restore refusal neither requires a reload nor rewrites the message", () => {
  const refused = { status: 400, code: "INVALID_INPUT", text: "expectedVersion must be a positive integer" };
  assert.equal(restoreNeedsReload(refused), false);
  assert.equal(restoreFailureText(refused), refused.text);
  const tooLarge = { status: 413, code: "PAYLOAD_TOO_LARGE", text: "too large to save another version" };
  assert.equal(restoreNeedsReload(tooLarge), false);
  assert.equal(restoreFailureText(tooLarge), tooLarge.text);
});

test("the hosted-transfer notice names the attached document as well as the source", () => {
  const c = classifyEditModel("muse-ember-free", { models: MODELS, chatModels: CHAT_MODELS });
  const notice = hostedTransferNotice(c);
  assert.match(notice, /website source and any attached document/);
  assert.match(notice, /Muse Ember 1\.1 \(free\)/);
});

// ---------- draft-save adoption (lost responses must not duplicate v1) ----------

const DRAFT_FILES = [
  { name: "index.html", content: "<html><body>Draft</body></html>" },
  { name: "style.css", content: "body { color: brass; }" },
];
const draftOf = (over = {}) => ({
  title: "Hero site",
  prompt: "make a hero",
  modelUsed: "auto",
  files: DRAFT_FILES,
  ...over,
});

test("draft files compare exactly by name+content, order-insensitive", () => {
  assert.equal(draftFilesEqual(DRAFT_FILES, [...DRAFT_FILES].reverse()), true);
  assert.equal(draftFilesEqual(DRAFT_FILES, DRAFT_FILES), true);
  assert.equal(
    draftFilesEqual(DRAFT_FILES, [{ name: "index.html", content: "<html><body>Other</body></html>" }, DRAFT_FILES[1]]),
    false,
  );
  assert.equal(draftFilesEqual(DRAFT_FILES, [DRAFT_FILES[0]]), false);
  assert.equal(draftFilesEqual(DRAFT_FILES, [{ name: "main.css", content: DRAFT_FILES[1].content }, DRAFT_FILES[0]]), false);
  const duplicated = [DRAFT_FILES[0], DRAFT_FILES[0]];
  assert.equal(draftFilesEqual(duplicated, [DRAFT_FILES[0], DRAFT_FILES[1]]), false);
});

test("candidate rows are picked by exact title and prompt match", () => {
  const rows = [
    { _id: ID_A, title: "Hero site", prompt: "make a hero", version: 1 },
    { _id: ID_B, title: "Hero site", prompt: "make something else", version: 1 },
    { _id: "c".repeat(24), title: "Other site", prompt: "make a hero", version: 1 },
  ];
  assert.deepEqual(draftCandidateRows(draftOf(), rows).map((r) => r._id), [ID_A]);
  assert.deepEqual(draftCandidateRows(draftOf(), []), []);
  assert.deepEqual(draftCandidateRows(draftOf(), null), []);
});

test("a lost-response first save is adopted by its original id on retry (no second POST)", () => {
  const draft = draftOf();
  const rows = [{ _id: ID_A, title: "Hero site", prompt: "make a hero", version: 1 }];
  const candidates = draftCandidateRows(draft, rows);
  assert.equal(candidates.length, 1);
  // Detail fetched for the candidate: same files, reversed order, version 1.
  const fetched = detail({ version: 1, title: "Hero site", prompt: "make a hero", files: [...DRAFT_FILES].reverse() });
  assert.equal(fetched._id, ID_A);
  const adopted = findAdoptableDraft(draft, [fetched]);
  assert.equal(adopted?._id, ID_A);
});

test("no matching v1 detail means nothing is adopted and the caller posts", () => {
  const draft = draftOf();
  assert.equal(findAdoptableDraft(draft, []), null);
  assert.equal(findAdoptableDraft(draft, [null, undefined]), null);
  // Differing files: a same-title/prompt site with other content is not the draft.
  const different = detail({ version: 1, files: files("different") });
  assert.equal(findAdoptableDraft(draft, [different]), null);
});

test("non-v1 or title/prompt-mismatched details are never adopted", () => {
  const draft = draftOf();
  const v2 = detail({ version: 2, files: DRAFT_FILES });
  assert.equal(findAdoptableDraft(draft, [v2]), null);
  const wrongTitle = detail({ version: 1, title: "Other", files: DRAFT_FILES });
  assert.equal(findAdoptableDraft(draft, [wrongTitle]), null);
  const wrongPrompt = detail({ version: 1, prompt: "do something else", files: DRAFT_FILES });
  assert.equal(findAdoptableDraft(draft, [wrongPrompt]), null);
  // A matching v1 later in the list is still found past non-matching details.
  const matching = detail({ version: 1, files: DRAFT_FILES });
  assert.equal(findAdoptableDraft(draft, [v2, matching])?._id, ID_A);
});

// ---------- head re-check failure (404 must not re-arm forever) ----------

test("a 404 while re-reading the head before retry is terminal, like the main catch", () => {
  const attempt = createBuildAttempt({
    kind: "edit", buildId: ID_A, expectedVersion: 2, prompt: "change it", checkHeadBeforeRetry: true,
  });
  const gone = headCheckFailureState({ status: 404, code: "NOT_FOUND", text: "Build session not found" }, attempt);
  assert.equal(gone.needsReload, true);
  assert.equal(gone.retryable, false);
  assert.equal(gone.attempt, null);
  assert.equal(gone.text, "Build session not found");
  assert.equal(gone.status, 404);
});

test("other head-check failures stay retryable and keep checking first", () => {
  const attempt = createBuildAttempt({
    kind: "edit", buildId: ID_A, expectedVersion: 2, prompt: "change it", checkHeadBeforeRetry: true,
  });
  const state = headCheckFailureState({ status: 503, code: "SERVICE_UNAVAILABLE", text: "unavailable" }, attempt);
  assert.equal(state.retryable, true);
  assert.equal(state.needsReload, undefined);
  assert.equal(state.attempt.checkHeadBeforeRetry, true);
  assert.equal(state.attempt.expectedVersion, 2);
  assert.match(state.text, /Couldn't verify the latest version before retrying/);
});

test("the activation load skips only a cache that already matches the row head", () => {
  // This is the guard the explicit Reload must not rely on: when the cached
  // version equals the row version the effect stays idle, so Reload has to
  // refetch the head itself (and does, unconditionally).
  assert.equal(shouldFetchHeadDetail(detail({ version: 2 }), { version: 2 }), false);
  assert.equal(shouldFetchHeadDetail(detail({ version: 2 }), null), false);
  assert.equal(shouldFetchHeadDetail(detail({ version: 1 }), { version: 2 }), true);
  assert.equal(shouldFetchHeadDetail({ _id: ID_A, version: 2 }, { version: 2 }), true);
  assert.equal(shouldFetchHeadDetail(null, { version: 1 }), true);
});

// ---------- component wiring (smoke-level pins) ----------

const readSrc = (rel) => readFileSync(new URL(`../src/${rel}`, import.meta.url), "utf8");

test("Chat navigates to Build when a website is clicked from Chats", () => {
  const chat = readSrc("components/Chat.jsx");
  assert.match(chat, /setView\("build"\)/);
  assert.match(chat, /Delete website/);
  assert.match(chat, /every version of this website/);
});

test("BuildView wires update, restore, reload and unsaved-save flows to the contract", () => {
  const buildView = readSrc("components/BuildView.jsx");
  assert.match(buildView, /Update site/);
  assert.match(buildView, /Restore version/);
  assert.match(buildView, /Reload latest version/);
  assert.match(buildView, /Save unsaved site/);
  assert.match(buildView, /buildId/);
  assert.match(buildView, /\/restore/);
  assert.match(buildView, /versions\//);
  assert.match(buildView, /api\.post\(\s*["']\/chat\/builds["']/);
});
