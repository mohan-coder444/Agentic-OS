// Pure Cookbook helpers. No React and no DOM, so `node --test` can load them.

export const ACTIVE_STATUSES = new Set([
  "queued",
  "listing",
  "sizing",
  "downloading",
  "preparing",
  "hashing",
  "uploading",
  "registering",
]);

export const NO_LOCAL_COPY_NOTE = "No local copy. The history entry can be removed.";

const DESKTOP_BACKEND = "ollama";
const LEGACY_BACKENDS = new Set(["vllm", "sglang"]);

// Windows desktop runs Ollama only. A saved vLLM/SGLang preview selection stays
// visible (marked legacy) so it is never changed silently; picking another
// backend is the explicit action that replaces it. The web app shows every backend.
export function visibleBackends(backends, desktop, selectedId) {
  const all = Array.isArray(backends) ? backends : [];
  if (!desktop) return all;
  const ollama = all.find((b) => b.id === DESKTOP_BACKEND) || {
    id: DESKTOP_BACKEND,
    label: "Ollama",
  };
  const out = [ollama];
  if (LEGACY_BACKENDS.has(selectedId)) {
    const saved = all.find((b) => b.id === selectedId) || { id: selectedId, label: selectedId };
    out.push({ ...saved, legacy: true });
  }
  return out;
}

export function downloadRowState(job) {
  const status = job?.status;
  if (ACTIVE_STATUSES.has(status)) {
    return { canDelete: false, badge: "running", showProgress: true };
  }
  if (status === "done") {
    if (job.local_files === false) {
      return {
        canDelete: true,
        badge: "no-local-copy",
        showProgress: false,
        note: NO_LOCAL_COPY_NOTE,
      };
    }
    return { canDelete: true, badge: "local", showProgress: true };
  }
  return {
    canDelete: true,
    badge: "failed",
    showProgress: status === "cancelled" && job?.bytes_done > 0,
  };
}

export function modelLabel(name) {
  return name == null ? "" : String(name);
}

export function deleteDownloadBody(repoId) {
  return `${repoId} local files and its history entry will be removed. Models registered in Ollama stay installed.`;
}

export function removeModelBody(name) {
  return `${modelLabel(name)} will be unregistered from Ollama through its API. Downloaded files stay on disk.`;
}

// Callers pass raw values. Each helper encodes exactly once; axios leaves the path as given.
export function encodeModelName(name) {
  return encodeURIComponent(modelLabel(name));
}

export function encodeRepoId(repoId) {
  return String(repoId ?? "")
    .split("/")
    .map(encodeURIComponent)
    .join("/");
}

export function servePath(name, suffix = "") {
  return `/cookbook/serve/${encodeModelName(name)}${suffix}`;
}

export function downloadedPath(repoId) {
  return `/cookbook/downloaded/${encodeRepoId(repoId)}`;
}

export function downloadJobPath(jobId, suffix = "") {
  return `/cookbook/download/${encodeURIComponent(jobId)}${suffix}`;
}

// Hands out tickets so only the newest async request may apply its result.
export function createLatestGuard() {
  let current = 0;
  return {
    begin: () => ++current,
    invalidate: () => {
      current += 1;
    },
    isCurrent: (ticket) => ticket === current,
  };
}

export function hfTokenNotice(desktop) {
  const envFile = "backend/services/cookbook/.env";
  if (desktop) {
    return {
      before: "No HuggingFace token set. Add ",
      envFile,
      after: " in the selected project folder, then restart Nexus AI.",
    };
  }
  return {
    before: "No HuggingFace token set — downloads run throttled (~1–2 MB/s). Add ",
    envFile,
    after: " and restart the cookbook container for full speed.",
  };
}

const BASE_SEPARATOR = ":";

function baseOf(tag) {
  const at = tag.indexOf(BASE_SEPARATOR);
  return at < 0 ? tag : tag.slice(0, at);
}

// Whether `active` (the stored full tag, or a name the user just picked) is the
// row shown as `name`. The server shows a short base only while it has exactly one
// live tag, so a full active tag matches a colon-free row of the same base only
// when no other listed row shares that base. Different explicit tags never match.
export function isActiveModel(active, name, served = []) {
  if (!active || !name || typeof active !== "string" || typeof name !== "string") return false;
  if (active === name) return true;
  if (name.includes(BASE_SEPARATOR) || !active.includes(BASE_SEPARATOR)) return false;
  if (baseOf(active) !== name) return false;
  const siblings = (Array.isArray(served) ? served : []).filter((entry) => {
    const other = typeof entry === "string" ? entry : entry?.name;
    return typeof other === "string" && other !== name && baseOf(other) === name;
  });
  return siblings.length === 0;
}

const ERROR_DEPTH = 3;

function detailParts(detail, depth) {
  if (detail == null || depth > ERROR_DEPTH) return "";
  if (typeof detail === "string") return detail.trim();
  if (typeof detail === "number" || typeof detail === "boolean") return String(detail);
  if (Array.isArray(detail)) {
    return detail
      .map((item) => detailParts(item, depth + 1))
      .filter(Boolean)
      .join("; ");
  }
  if (typeof detail !== "object") return "";
  const message = ["message", "msg", "detail", "error"]
    .map((key) => detailParts(detail[key], depth + 1))
    .find(Boolean);
  if (!message) return "";
  const where = Array.isArray(detail.loc)
    ? detail.loc.filter((part) => part !== "body" && part !== "query" && (typeof part === "string" || typeof part === "number")).join(".")
    : "";
  const candidates = Array.isArray(detail.candidates)
    ? detail.candidates.filter((c) => typeof c === "string" && c).join(", ")
    : "";
  const base = where ? `${where}: ${message}` : message;
  return candidates ? `${base} (candidates: ${candidates})` : base;
}

// Turns any API error detail (string, {message, candidates}, validation array) into
// plain text, so no object ever reaches a React child.
export function errorText(detail, fallback = "Request failed") {
  return detailParts(detail, 0) || fallback;
}

export function apiErrorText(error, fallback = "Request failed") {
  const fromDetail = detailParts(error?.response?.data?.detail, 0);
  if (fromDetail) return fromDetail;
  return detailParts(error?.message, 0) || fallback;
}
