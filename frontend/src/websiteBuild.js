// Pure logic for saved-website editing in the Build view.
//
// Everything here is framework-free so the rules that protect a saved site —
// which version is the head, which model may edit it, whether a late response
// may still be applied, and whether a retry must re-check the head first —
// can be unit-tested without rendering. The components own the effects and
// the rendering; these helpers own the decisions.

const SAVED_BUILD_ID = /^[0-9a-f]{24}$/i;

export function isSavedBuildId(id) {
  return typeof id === "string" && SAVED_BUILD_ID.test(id);
}

export function isEphemeralBuildId(id) {
  return typeof id === "string" && id.startsWith("local-");
}

// The id of the site a deletion just removed. Callers compare a remembered
// selection against it to clear storage for exactly that site.
export function destroyedSelectionFor(id) {
  return typeof id === "string" && id ? id : null;
}

// ---------- remembered selection (id only, per account and origin) ----------

function selectionKey(ownerId, origin) {
  if (!ownerId) return null;
  return `nexus:selected-build:${encodeURIComponent(origin || "")}:${encodeURIComponent(ownerId)}`;
}

function focusKey(ownerId, origin) {
  if (!ownerId) return null;
  return `nexus:build-focus:${encodeURIComponent(origin || "")}:${encodeURIComponent(ownerId)}`;
}

function safeGet(storage, key) {
  if (!storage || !key) return null;
  try {
    return storage.getItem(key);
  } catch {
    return null;
  }
}

function safeSet(storage, key, value) {
  if (!storage || !key) return;
  try {
    if (value === null) storage.removeItem(key);
    else storage.setItem(key, value);
  } catch {
    /* private mode / disabled storage: selection simply does not persist */
  }
}

export function readSelectedBuildId(storage, ownerId, origin) {
  const value = safeGet(storage, selectionKey(ownerId, origin));
  return isSavedBuildId(value) ? value : null;
}

export function writeSelectedBuildId(storage, ownerId, buildId, origin) {
  safeSet(
    storage,
    selectionKey(ownerId, origin),
    isSavedBuildId(buildId) ? buildId : null
  );
}

export function clearSelectedBuildId(storage, ownerId, origin) {
  safeSet(storage, selectionKey(ownerId, origin), null);
}

export function readBuildFocus(storage, ownerId, origin) {
  return safeGet(storage, focusKey(ownerId, origin)) === "1";
}

export function writeBuildFocus(storage, ownerId, focused, origin) {
  safeSet(storage, focusKey(ownerId, origin), focused ? "1" : null);
}

// On refresh the last saved site for this account reopens; the Build view
// itself is only restored when this tab was actually on it, so a refresh in
// Chats never hijacks navigation. A stored id that is no longer in the
// account's list (deleted elsewhere, foreign) restores nothing.
export function planRefreshRestore({ builds, storedId, hadBuildFocus }) {
  if (!isSavedBuildId(storedId)) return { buildId: null, view: null };
  const known = Array.isArray(builds) && builds.some((b) => b && b._id === storedId);
  if (!known) return { buildId: null, view: null };
  return { buildId: storedId, view: hadBuildFocus ? "build" : null };
}

// ---------- head version vs viewed version ----------

function asVersion(value) {
  const n = Number(value);
  return Number.isInteger(n) && n >= 1 ? n : null;
}

// The latest saved version: the detail's own version wins, then the list
// row's, and legacy documents without a version field read as version 1.
export function headVersionOf(detail, summary) {
  return asVersion(detail?.version) ?? asVersion(summary?.version) ?? 1;
}

export function isLatestView(viewVersion, headVersion) {
  if (viewVersion === null || viewVersion === undefined) return true;
  return asVersion(viewVersion) === asVersion(headVersion);
}

export function versionSummariesOf(detail, headVersion) {
  const head = asVersion(headVersion) ?? 1;
  const raw = Array.isArray(detail?.versions) ? detail.versions : [];
  const summaries = raw
    .map((v) => (v ? asVersion(v.version) : null))
    .filter((v) => v !== null)
    .sort((a, b) => a - b)
    .map((version) => {
      const source = raw.find((v) => asVersion(v?.version) === version) || {};
      return {
        version,
        prompt: source.prompt ?? "",
        modelUsed: source.modelUsed ?? "auto",
        updatedAt: source.updatedAt ?? null,
      };
    });
  if (!summaries.some((s) => s.version === head)) summaries.push({ version: head });
  return summaries.sort((a, b) => a.version - b.version);
}

// ---------- which model may edit a saved site ----------

const HOSTED_PROVIDERS = new Set(["gemini", "mistral", "openrouter"]);

export function supportedEditLabels({ chatModels } = {}) {
  const labels = ["Auto (edits locally)", "a local model"];
  for (const m of chatModels || []) {
    if (m?.label && !labels.includes(m.label)) labels.push(m.label);
  }
  return labels;
}

// Mirrors the server's edit routing (websiteEdit.js): selected workspace
// context and Auto always edit locally; only an explicit configured hosted
// chat model (the `chatModels` registry, or a keyed hosted entry in the
// coding list whose modelId is itself) sends the site source off-machine.
// Older provider choices are unsupported rather than silently rerouted.
export function classifyEditModel(modelId, { models, chatModels, hasWorkspaceContext } = {}) {
  const model = (models || []).find((m) => m && m.id === modelId);
  const chat = (chatModels || []).find((m) => m && m.id === modelId);
  const label = model?.label || chat?.label || modelId || "That model";
  const local = (extra = {}) => ({
    kind: "local",
    modelId,
    label,
    provider: model?.provider || "local",
    sendsSource: false,
    ...extra,
  });
  if (hasWorkspaceContext) return local({ forcedLocal: true });
  if (modelId === "auto") return local();
  if (model?.provider === "local" || (typeof modelId === "string" && modelId.startsWith("local:"))) {
    return local();
  }
  if (chat) {
    return { kind: "hosted", modelId, label: chat.label || label, provider: chat.provider, sendsSource: true };
  }
  if (model && HOSTED_PROVIDERS.has(model.provider) && model.modelId === model.id) {
    return { kind: "hosted", modelId, label, provider: model.provider, sendsSource: true };
  }
  return { kind: "unsupported", modelId, label, provider: model?.provider || null, sendsSource: false };
}

export function hostedTransferNotice(classification) {
  if (!classification?.sendsSource) return null;
  return `Explicit hosted edit — your website source and any attached document will be sent to ${classification.label} to make this update. Choose Auto or a local model to keep the source on this machine.`;
}

export function unsupportedEditNotice(classification, ctx = {}) {
  const label = classification?.label || "That model";
  return `${label} cannot edit a saved website. Supported choices are ${supportedEditLabels(ctx).join(", ")}.`;
}

// ---------- generation/edit attempts (one shared path for send and retry) ----------

export function createBuildAttempt(fields = {}) {
  const kind = fields.kind === "edit" ? "edit" : "create";
  return {
    kind,
    token: fields.token ?? null,
    ownerId: fields.ownerId ?? null,
    epoch: fields.epoch ?? null,
    buildId: kind === "edit" ? fields.buildId ?? null : null,
    expectedVersion: kind === "edit" ? asVersion(fields.expectedVersion) : null,
    selectionAtStart: fields.selectionAtStart ?? null,
    prompt: fields.prompt ?? "",
    model: fields.model || "auto",
    workspaceContext: fields.workspaceContext,
    extractedText: fields.extractedText || undefined,
    fileName: fields.fileName || undefined,
    stored: Boolean(fields.stored),
    checkHeadBeforeRetry: Boolean(fields.checkHeadBeforeRetry),
  };
}

// The POST /agent/run body for an attempt. An edit pairs buildId with the
// expected head version and never carries client-supplied files or a
// conversation: the server resolves the saved source itself.
export function buildAgentRequestBody(attempt) {
  return {
    prompt: attempt.prompt,
    agent: "coding",
    model: attempt.model,
    ...(attempt.workspaceContext ? { workspaceContext: attempt.workspaceContext } : {}),
    ...(attempt.kind === "edit" && attempt.buildId && attempt.expectedVersion
      ? { buildId: attempt.buildId, expectedVersion: attempt.expectedVersion }
      : {}),
    ...(attempt.extractedText ? { extractedText: attempt.extractedText, fileName: attempt.fileName } : {}),
    ...(attempt.stored ? { retry: true } : {}),
  };
}

// Blocks a submission before any request, with the reason the user sees.
export function validateBuildSubmission({ kind, draftActive, latestView, classification, supportedLabels }) {
  if (draftActive) {
    return "Save the unsaved site before editing it. Editing stays disabled until the site is saved.";
  }
  if (kind === "edit" && latestView === false) {
    return "Only the latest version of a website can be edited. Go back to the latest version to make this change.";
  }
  if (kind === "edit" && classification?.kind === "unsupported") {
    const labels = supportedLabels?.length ? supportedLabels : ["Auto (edits locally)", "a local model"];
    return `${classification.label} cannot edit a saved website. Supported choices are ${labels.join(", ")}.`;
  }
  return null;
}

// ---------- stale-result guard ----------

// An attempt may only change the UI if it is still the current request for
// the same account looking at the same selection. The token covers actions
// taken inside the Build view; owner and selection come from the store, so
// they also catch navigation taken while the view was unmounted. When a
// create started from a blank selection, the epoch is the only signal that
// "New build" was clicked again (the id stayed null): any later epoch means
// the user started over and the result must be ignored.
export function isStaleBuildAttempt(attempt, { currentToken, currentOwnerId, currentActiveBuildId, currentEpoch }) {
  if (!attempt) return true;
  if (attempt.token !== null && attempt.token !== undefined && currentToken !== attempt.token) return true;
  if (attempt.ownerId && currentOwnerId !== attempt.ownerId) return true;
  const expectedActive = attempt.kind === "edit" ? attempt.buildId : attempt.selectionAtStart;
  if (expectedActive !== null && expectedActive !== undefined) {
    return currentActiveBuildId !== expectedActive;
  }
  if (attempt.epoch !== null && attempt.epoch !== undefined) {
    return currentEpoch !== attempt.epoch;
  }
  return false;
}

// ---------- ambiguous retries ----------

// A timeout or gateway fault on an edit may mean the save actually landed;
// the head must be re-read before the edit is replayed.
export function isAmbiguousEditFailure({ code, status } = {}) {
  return (
    status === 0 ||
    status === 502 ||
    status === 503 ||
    status === 504 ||
    code === "SERVICE_UNAVAILABLE"
  );
}

export function retryNeedsHeadCheck(attempt) {
  return Boolean(attempt && attempt.kind === "edit" && attempt.checkHeadBeforeRetry);
}

// The error state after the pre-retry head re-read itself fails. A 404 is
// terminal, exactly like the main catch's gone case: the site no longer
// exists for this account, so re-arming "Retry update" would loop forever
// against the same missing id — offer a reload instead. Any other failure
// (offline, gateway fault) keeps the attempt armed; the retry re-checks
// the head first either way.
export function headCheckFailureState(info = {}, attempt) {
  if (info.status === 404) {
    return {
      text: info.text || "That item no longer exists.",
      retryable: false,
      code: info.code ?? null,
      status: info.status,
      attempt: null,
      needsReload: true,
    };
  }
  return {
    text: `Couldn't verify the latest version before retrying, so nothing was replayed. Retry will check the version again first. (${info.text || "The service didn't answer."})`,
    retryable: true,
    code: info.code ?? null,
    status: info.status ?? 0,
    attempt: attempt ? { ...attempt, checkHeadBeforeRetry: true } : attempt,
  };
}

export function assessRefreshedHead({ expectedVersion, fetchedVersion }) {
  const fetched = asVersion(fetchedVersion);
  const expected = asVersion(expectedVersion);
  if (fetched === null || expected === null) return { action: "conflict", fetchedVersion: fetched };
  if (fetched === expected) return { action: "retry", fetchedVersion: fetched };
  if (fetched > expected) return { action: "advanced", fetchedVersion: fetched };
  return { action: "conflict", fetchedVersion: fetched };
}

export function isBuildConflict({ code, status } = {}) {
  return code === "BUILD_CONFLICT" || status === 409;
}

// Whether a failed restore leaves the cached head unreliable enough that
// the user must reload the latest version. An ambiguous failure (timeout
// or gateway fault) may have landed server-side, so the head shown here
// can already be stale; a conflict or a missing site needs the same reload.
export function restoreNeedsReload(info = {}) {
  return isBuildConflict(info) || info.status === 404 || isAmbiguousEditFailure(info);
}

export function restoreFailureText(info = {}) {
  if (isBuildConflict(info)) {
    return "This website has changed since you loaded it, so the restore was not applied over the newer version. Reload the latest version, then restore again if you still want to.";
  }
  if (isAmbiguousEditFailure(info)) {
    return "The restore may have been saved — the connection failed before the result came back, so the latest version shown here may be stale. Reload the latest version before trying again.";
  }
  return info.text || "The restore failed.";
}

// Whether the activation load should fetch the head detail: only when the
// cache has no files or no longer matches the list row's version. The
// explicit Reload action deliberately does not use this — it always
// refetches, including when the cached version still equals the row's
// (the exact case after an ambiguous restore that landed server-side).
export function shouldFetchHeadDetail(cachedDetail, row) {
  if (!cachedDetail?.files) return true;
  if (row?.version == null) return false;
  return cachedDetail.version !== row.version;
}

// ---------- unsaved first-save retry ----------

export function draftSaveBody({ prompt, files, modelUsed, title }) {
  return { prompt, files, modelUsed: modelUsed || "auto", title: title || (prompt || "").slice(0, 60) };
}

function draftTitleOf(draft) {
  return draft?.title || (draft?.prompt || "").slice(0, 60);
}

// Exact file-set equality by name+content, order-insensitive. Duplicates
// count: the same file listed twice is a different set from two distinct
// files. Anything malformed simply does not match.
export function draftFilesEqual(aFiles, bFiles) {
  if (!Array.isArray(aFiles) || !Array.isArray(bFiles)) return false;
  if (aFiles.length !== bFiles.length) return false;
  const counts = new Map();
  const keyOf = (f) =>
    f && typeof f.name === "string" && typeof f.content === "string" ? `${f.name}\0${f.content}` : null;
  for (const f of aFiles) {
    const k = keyOf(f);
    if (k === null) return false;
    counts.set(k, (counts.get(k) || 0) + 1);
  }
  for (const f of bFiles) {
    const k = keyOf(f);
    if (k === null) return false;
    const remaining = counts.get(k) || 0;
    if (remaining === 0) return false;
    counts.set(k, remaining - 1);
  }
  return true;
}

// List rows that could be the draft's earlier landed save: exact title and
// prompt match. Callers fetch each candidate's detail before deciding.
export function draftCandidateRows(draft, rows) {
  if (!draft || !Array.isArray(rows)) return [];
  const title = draftTitleOf(draft);
  return rows.filter((r) => r && r.title === title && r.prompt === draft.prompt);
}

// The adoptable earlier save, if any: a fetched detail at version 1 whose
// title/prompt match the draft and whose latest files are exactly the
// draft's files. Only a first save can be adopted this way — anything
// newer, or with different files, is a different site and the caller must
// post the draft as its own v1 instead.
export function findAdoptableDraft(draft, details) {
  if (!draft?.files?.length || !Array.isArray(details)) return null;
  const title = draftTitleOf(draft);
  for (const d of details) {
    if (!d || asVersion(d.version) !== 1) continue;
    if (d.title !== title || d.prompt !== draft.prompt) continue;
    if (draftFilesEqual(d.files, draft.files)) return d;
  }
  return null;
}
