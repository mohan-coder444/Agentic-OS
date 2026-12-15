import { Suspense, lazy, useEffect, useMemo, useRef, useState } from "react";
import { useSelector } from "react-redux";
import { store, useWorkspaceDispatch } from "../store";
import { motion, AnimatePresence } from "framer-motion";
import {
  HiOutlineArrowDownTray,
  HiOutlineArrowPath,
  HiOutlineArrowUp,
  HiOutlineBolt,
  HiOutlineChevronDown,
  HiOutlineCodeBracket,
  HiOutlineComputerDesktop,
  HiOutlineDevicePhoneMobile,
  HiOutlineDeviceTablet,
  HiOutlineDocumentText,
  HiOutlineEye,
  HiOutlineFolderOpen,
  HiOutlinePaperClip,
  HiOutlineXMark,
} from "react-icons/hi2";
import api from "../axios";
import { describeAgentError } from "../agentError";
import LoadingAnimation from "./LoadingAnimation";
import DesktopAttendanceBuild from "./DesktopAttendanceBuild";
import DataApps from "../dataApps/DataApps";
import { ContextBar, useWorkspace } from "../workspace";
import { Badge, Button, Dot, IconButton, Skeleton, cx } from "../ui/primitives";
import { desktopBridge } from "../ui/desktopBridge";
import { useToast } from "../ui/toast";
import { useConfirm } from "../ui/confirm";
import {
  setModels,
  setChatModels,
  setSelectedModel,
  addBuild,
  applySavedBuild,
  cacheBuildVersion,
  removeBuild,
  setActiveBuildId,
} from "../slices/builderSlice";
import {
  assessRefreshedHead,
  buildAgentRequestBody,
  classifyEditModel,
  createBuildAttempt,
  draftCandidateRows,
  draftSaveBody,
  findAdoptableDraft,
  headCheckFailureState,
  headVersionOf,
  hostedTransferNotice,
  isAmbiguousEditFailure,
  isBuildConflict,
  isEphemeralBuildId,
  isLatestView,
  isStaleBuildAttempt,
  restoreFailureText,
  restoreNeedsReload,
  retryNeedsHeadCheck,
  shouldFetchHeadDetail,
  supportedEditLabels,
  unsupportedEditNotice,
  validateBuildSubmission,
  versionSummariesOf,
} from "../websiteBuild";

const CodeEditor = lazy(() => import("../ui/CodeEditor"));

// The local attendance project exists only in the desktop app, and only when
// the preload bridge carries all three attendance calls. The browser build has
// no window.nexus at all, so everything below stays exactly as it was on web.
const ATTENDANCE_BRIDGE =
  desktopBridge &&
  typeof desktopBridge.attendanceOpen === "function" &&
  typeof desktopBridge.attendanceSave === "function" &&
  typeof desktopBridge.attendanceEdit === "function"
    ? desktopBridge
    : null;

const EXAMPLES = [
  {
    label: "Landing",
    text: "Landing page for a dark-mode note-taking app called Fable, with pricing and testimonials",
  },
  {
    label: "Portfolio",
    text: "Portfolio site for a photographer named Vera, editorial serif type, image-first",
  },
  {
    label: "Product",
    text: "Product page for wireless earbuds, brutalist design, bold typography",
  },
];

const DEVICES = [
  { id: "desktop", icon: HiOutlineComputerDesktop, label: "Desktop" },
  { id: "tablet", icon: HiOutlineDeviceTablet, label: "Tablet" },
  { id: "mobile", icon: HiOutlineDevicePhoneMobile, label: "Mobile" },
];

/**
 * BuildView — Antigravity-style IDE for the coding agent.
 *
 * Layout: preview left, Monaco editor + file tabs right, prompt input pinned
 * to the bottom, model dropdown in the top bar. Sidebar (in Chat.jsx) shows
 * saved sessions when Build view is active.
 *
 * State is Redux-backed via builderSlice so switching sidebar sessions
 * survives view toggles and reloads.
 */
export default function BuildView() {
  const { workspaceContext } = useWorkspace();
  const [dataOpen, setDataOpen] = useState(false);
  const dispatch = useWorkspaceDispatch();
  const toast = useToast();
  const confirm = useConfirm();
  const { models, chatModels, selectedModel, activeBuildId, builds, buildsById, versionsById } =
    useSelector((s) => s.builder);
  const ownerId = useSelector((s) => s.user.userData?._id) || null;

  const [prompt, setPrompt] = useState("");
  const [sending, setSending] = useState(false);
  const [activeIdx, setActiveIdx] = useState(0);
  const [tab, setTab] = useState("preview"); // preview | code
  const [device, setDevice] = useState("desktop");
  const [previewKey, setPreviewKey] = useState(0);
  const [previewReady, setPreviewReady] = useState(false);
  const [modelMenuOpen, setModelMenuOpen] = useState(false);
  // Attached reference file (PDF or PPTX). Its extracted text gets injected
  // into the coding agent's prompt as REFERENCE MATERIAL so the site grounds
  // in real content from the deck/document instead of inventing generic copy.
  const [attachedFile, setAttachedFile] = useState(null);
  const [buildError, setBuildError] = useState(null);
  // Version picker state: `viewVersion` is the snapshot being previewed
  // (null = the latest/head version), `snapshotBuild` its fetched files.
  // The head itself always lives in buildsById; viewing never overwrites it.
  const [viewVersion, setViewVersion] = useState(null);
  const [snapshotBuild, setSnapshotBuild] = useState(null);
  const [versionLoading, setVersionLoading] = useState(false);
  // Desktop-only: the local attendance workspace replaces the Build body while
  // it is open. Web never sets this because the entry does not exist there.
  const [attendanceOpen, setAttendanceOpen] = useState(false);
  const inputRef = useRef(null);
  const modelMenuRef = useRef(null);
  const fileInputRef = useRef(null);
  // Monotonic request token: every new request (and every navigation that
  // supersedes one) bumps it, so a late response can tell it is no longer
  // the current request even before owner/selection are compared.
  const tokenRef = useRef(0);

  // The active artifact comes from the cache. `null` means empty state.
  // `latestDetail` is always the head version; `artifact` is what is being
  // viewed — the head, or the picked older snapshot while one is open.
  const latestDetail = activeBuildId ? buildsById[activeBuildId] : null;
  const activeRow = builds.find((b) => b._id === activeBuildId) || null;
  const draftActive = Boolean(
    latestDetail && (latestDetail._ephemeral || isEphemeralBuildId(latestDetail._id))
  );
  const headVersion = draftActive ? 1 : headVersionOf(latestDetail, activeRow);
  const latestView = isLatestView(viewVersion, headVersion);
  const viewedBuild =
    !draftActive && !latestView
      ? snapshotBuild || versionsById[activeBuildId]?.[viewVersion] || null
      : null;
  const artifact = draftActive || latestView ? latestDetail : viewedBuild || latestDetail;
  const savedArtifact = Boolean(artifact && !draftActive);
  // A saved site is selected as soon as its id is active, even while its
  // detail is still loading: submitting then is an edit of that site (the
  // server resolves the files), never an implicit new build.
  const savedSelection = Boolean(activeBuildId && !draftActive && !isEphemeralBuildId(activeBuildId));
  const files = artifact?.files || [];
  const activeFile = files[activeIdx];
  const versionsList = draftActive ? [] : versionSummariesOf(latestDetail || viewedBuild, headVersion);
  const editClassification = classifyEditModel(selectedModel, {
    models,
    chatModels,
    hasWorkspaceContext: Boolean(workspaceContext),
  });
  const supportedLabels = supportedEditLabels({ chatModels });
  const hostedNotice = savedSelection && latestView ? hostedTransferNotice(editClassification) : null;
  const unsupportedNotice =
    savedSelection && latestView && editClassification.kind === "unsupported"
      ? unsupportedEditNotice(editClassification, { chatModels })
      : null;

  // Capture the identity of a new request: token, account, selection epoch
  // and the selection it started from. Completions compare all of it via
  // `isCurrentAttempt` (store-backed, so navigation taken while this view
  // was unmounted is caught too) and stale results change nothing.
  const captureAttempt = (kind, buildId, extra = {}) => {
    tokenRef.current += 1;
    const s = store.getState();
    return createBuildAttempt({
      kind,
      token: tokenRef.current,
      ownerId: s.user.userData?._id || null,
      epoch: s.builder.selectionEpoch,
      selectionAtStart: s.builder.activeBuildId,
      buildId: buildId ?? s.builder.activeBuildId,
      ...extra,
    });
  };
  const isCurrentAttempt = (attempt) =>
    !isStaleBuildAttempt(attempt, {
      currentToken: tokenRef.current,
      currentOwnerId: store.getState().user.userData?._id || null,
      currentActiveBuildId: store.getState().builder.activeBuildId,
      currentEpoch: store.getState().builder.selectionEpoch,
    });

  // Fetch model list once on mount. Cached in Redux so switching views
  // doesn't refetch. `chatModels` rides along: the supported explicit
  // choices for editing a saved site.
  useEffect(() => {
    if (models.length > 0) return;
    api
      .get("/agent/models")
      .then((r) => {
        dispatch(setModels(r.data.models || []));
        dispatch(setChatModels(r.data.chatModels || []));
      })
      .catch((e) => console.warn("failed to load models:", e.message));
  }, [dispatch, models.length]);

  // Switching sites/accounts (or starting a New build) supersedes anything
  // in flight, drops the previous site's error/retry and version view, and
  // returns to the preview of the newly selected site. The error is keyed
  // to the attempt's owner + selection in `runBuildAttempt`, and cleared
  // here so a sticky Retry can never fire against a different site.
  useEffect(() => {
    tokenRef.current += 1;
    setSending(false);
    setViewVersion(null);
    setSnapshotBuild(null);
    setVersionLoading(false);
    setBuildError(null);
    setActiveIdx(0);
    setTab("preview");
  }, [activeBuildId, ownerId]);

  // Load the head detail when the cache is missing or behind the list row's
  // version (e.g. reopening after a refresh). Guarded by the same stale
  // check as generation, so a slow fetch cannot overwrite a newer selection.
  useEffect(() => {
    if (!activeBuildId || isEphemeralBuildId(activeBuildId)) return;
    const row = builds.find((b) => b._id === activeBuildId);
    if (!shouldFetchHeadDetail(buildsById[activeBuildId], row)) return;
    const attempt = captureAttempt("edit", activeBuildId);
    api
      .get(`/chat/builds/${activeBuildId}`)
      .then((r) => {
        if (!isCurrentAttempt(attempt) || !r.data.build) return;
        dispatch(applySavedBuild(r.data.build));
      })
      .catch((e) => console.warn("failed to load build:", e.message));
    // captureAttempt/isCurrentAttempt read refs and the store, deliberately
    // not effect deps.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeBuildId, builds, buildsById, dispatch]);

  // Close model dropdown on outside click or Escape.
  useEffect(() => {
    if (!modelMenuOpen) return undefined;
    const onClick = (e) => {
      if (modelMenuRef.current && !modelMenuRef.current.contains(e.target)) {
        setModelMenuOpen(false);
      }
    };
    const onKey = (e) => {
      if (e.key === "Escape") setModelMenuOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onClick);
      document.removeEventListener("keydown", onKey);
    };
  }, [modelMenuOpen]);

  // Preview doc: multi-file (html+css+js) or single-file HTML.
  const previewDoc = useMemo(() => {
    if (!files.length) return "";
    const html = files.find((f) => f.name === "index.html")?.content || "";
    const css = files.find((f) => f.name === "style.css")?.content || "";
    const js = files.find((f) => f.name === "script.js")?.content || "";
    if (!css && !js) return html;
    if (/<html[\s>]/i.test(html)) {
      return html
        .replace(/<\/head>/i, `<style>${css}</style></head>`)
        .replace(/<\/body>/i, `<script>${js}</script></body>`);
    }
    return `<!DOCTYPE html><html><head><style>${css}</style></head><body>${html}<script>${js}</script></body></html>`;
  }, [files]);

  const currentModel = models.find((m) => m.id === selectedModel) || models[0];

  // A new document (or a manual reload) needs a fresh loading state — the
  // iframe paints on its own schedule once its webfonts and images land.
  useEffect(() => {
    setPreviewReady(false);
  }, [previewDoc, previewKey]);

  const clearAttachedFile = () => {
    setAttachedFile(null);
    if (fileInputRef.current) fileInputRef.current.value = "";
  };

  const handleUpload = async (e) => {
    const f = e.target.files?.[0];
    if (!f) return;
    // Show the chip immediately so the user sees the upload is in flight.
    setAttachedFile({ name: f.name, size: f.size, type: f.type, uploading: true });
    try {
      const form = new FormData();
      form.append("file", f);
      const res = await api.post("/agent/upload", form);
      const { fileName, fileType, extractedText } = res.data;
      if (res.data.vectorError) {
        toast.error("Not added to your library", res.data.vectorError);
      }
      if (!extractedText && fileType !== "image") {
        toast.info(
          "No text extracted",
          "The build will still work, but without reference material from that file."
        );
      }
      setAttachedFile({
        name: f.name,
        size: f.size,
        type: f.type,
        fileName,
        fileType,
        extractedText: extractedText || "",
      });
    } catch (err) {
      const msg = err.response?.data?.message || err.message;
      toast.error("Upload failed", msg);
      clearAttachedFile();
    }
  };

  const resetToLatestPreview = () => {
    setViewVersion(null);
    setSnapshotBuild(null);
    setActiveIdx(0);
    setTab("preview");
    setPreviewKey((k) => k + 1);
  };

  // A 200 with no files is still a failure. Keep the panel (and the attempt,
  // which the agent answered, so `stored` stays true) rather than clearing
  // it and leaving the user with nothing.
  const noCodeError = (attempt) => ({
    text: "The model answered, but it produced no code. Try being more specific about the site you want.",
    retryable: true,
    code: "NO_CODE",
    status: 0,
    attempt: { ...attempt, stored: true },
  });

  // The one path behind Generate, Update site and every Retry. A fresh
  // attempt and a retry differ only in where their captured fields came
  // from: the composer now, or the failed attempt's preserved prompt,
  // model, workspace context and reference material. The preview of the
  // last saved version stays visible throughout; only a verified save
  // replaces it. Anything that finishes after the user switched site or
  // account, started over, or deleted the site is ignored entirely.
  const runBuildAttempt = async (attempt) => {
    setSending(true);
    try {
      // An ambiguous edit failure (timeout/gateway fault) may have saved
      // anyway. Re-read the head first: unchanged means the original
      // expected version may be retried; advanced means the timed-out edit
      // (or someone else's) already landed and must not be replayed.
      if (retryNeedsHeadCheck(attempt)) {
        let fetched;
        try {
          const r = await api.get(`/chat/builds/${attempt.buildId}`);
          fetched = r.data.build;
        } catch (e) {
          if (!isCurrentAttempt(attempt)) return;
          const info = describeAgentError(e);
          // A 404 here is the main catch's gone case (needsReload, not
          // retryable); anything else stays armed to re-check first.
          setBuildError(headCheckFailureState(info, attempt));
          toast.error("Couldn't check the latest version", info.text);
          return;
        }
        if (!isCurrentAttempt(attempt)) return;
        const assess = assessRefreshedHead({
          expectedVersion: attempt.expectedVersion,
          fetchedVersion: fetched?.version,
        });
        if (assess.action === "advanced") {
          if (fetched) dispatch(applySavedBuild(fetched));
          setBuildError({
            text: `A newer version (version ${assess.fetchedVersion}) exists now. Your timed-out update may well have saved, or the site changed elsewhere. The edit was not replayed — review the newer version before editing again.`,
            retryable: false,
            code: "BUILD_ADVANCED",
            status: 0,
            attempt: null,
            needsReload: true,
          });
          toast.error("A newer version exists", `Version ${assess.fetchedVersion} is now the latest. Review it before editing again.`);
          return;
        }
        if (assess.action !== "retry") {
          setBuildError({
            text: "The website's latest version couldn't be verified, so the edit was not replayed. Reload the latest version to check before trying again.",
            retryable: false,
            code: "BUILD_UNVERIFIED",
            status: 0,
            attempt: null,
            needsReload: true,
          });
          return;
        }
        if (fetched) dispatch(applySavedBuild(fetched));
      }

      const res = await api.post("/agent/run", buildAgentRequestBody(attempt));
      if (!isCurrentAttempt(attempt)) return;
      const gen = res.data.artifacts?.[0];

      if (attempt.kind === "edit") {
        const saved = res.data.build;
        if (saved && res.data.buildId === attempt.buildId && saved.version === attempt.expectedVersion + 1) {
          // The returned build is authoritative: cache its exact version,
          // keep the sidebar's single row, and show the new latest.
          dispatch(applySavedBuild(saved));
          resetToLatestPreview();
          setBuildError(null);
          toast.success("Site updated", `Saved as version ${saved.version}.`);
        } else if (gen?.files?.length) {
          // The contract says an edit only answers once saved; anything
          // else is unverified, so offer a reload rather than marking it.
          setBuildError({
            text: "The edit was generated but its save could not be verified, so it has not been marked saved. Reload the latest version to check what is saved before trying again.",
            retryable: false,
            code: "BUILD_UNVERIFIED",
            status: 0,
            attempt: null,
            needsReload: true,
          });
        } else {
          setBuildError(noCodeError(attempt));
        }
        return;
      }

      const buildId = res.data.buildId;
      const saved = res.data.build;
      if (gen?.files?.length && buildId) {
        dispatch(
          addBuild(
            saved?.files
              ? saved
              : {
                  _id: buildId,
                  title: attempt.prompt.slice(0, 60),
                  prompt: attempt.prompt,
                  modelUsed: gen.modelUsed || attempt.model,
                  files: gen.files,
                  version: 1,
                  createdAt: new Date().toISOString(),
                  updatedAt: new Date().toISOString(),
                }
          )
        );
        resetToLatestPreview();
        setBuildError(null);
      } else if (gen?.files?.length) {
        // Generation worked but the first save did not. Keep the site as an
        // explicitly unsaved draft in memory only: downloadable and
        // save-retryable, never editable, and warned about in the banner.
        dispatch(
          addBuild({
            _id: `local-${Date.now()}`,
            title: attempt.prompt.slice(0, 60),
            prompt: attempt.prompt,
            modelUsed: gen.modelUsed || attempt.model,
            files: gen.files,
            version: 1,
            _ephemeral: true,
          })
        );
        resetToLatestPreview();
        setBuildError(null);
        toast.info("Generated but not saved", "Download it now, or save it from the banner. Refreshing or switching accounts discards it.");
      } else {
        setBuildError(noCodeError(attempt));
      }
    } catch (err) {
      if (!isCurrentAttempt(attempt)) return;
      const info = describeAgentError(err);
      const conflict = isBuildConflict(info);
      const gone = info.status === 404;
      setBuildError({
        text: conflict
          ? "This website has changed since you loaded it, so your edit was not saved over the newer version. Reload the latest version, review it, then try the edit again."
          : info.text,
        retryable: conflict || gone ? false : info.retryable,
        code: info.code,
        status: info.status,
        needsReload: attempt.kind === "edit" && (conflict || gone),
        attempt:
          conflict || gone
            ? null
            : {
                ...attempt,
                stored: info.stored,
                checkHeadBeforeRetry: attempt.kind === "edit" && isAmbiguousEditFailure(info),
              },
      });
      toast.error(attempt.kind === "edit" ? "Update failed" : "Generation failed", info.text);
    } finally {
      if (isCurrentAttempt(attempt)) {
        setSending(false);
        inputRef.current?.focus();
      }
    }
  };

  const handleGenerate = () => {
    if (sending) return;
    const request = prompt.trim();
    if (!request) return;
    const kind = savedSelection ? "edit" : "create";
    const problem = validateBuildSubmission({
      kind,
      draftActive,
      latestView,
      classification: editClassification,
      supportedLabels,
    });
    if (problem) {
      tokenRef.current += 1;
      setBuildError({ text: problem, retryable: false, code: "INVALID_INPUT", status: 400, attempt: null });
      toast.error(kind === "edit" ? "Update blocked" : "Generation blocked", problem);
      return;
    }
    // The attempt captures everything the retry needs before the composer
    // is cleared, so retrying never depends on what is typed afterwards.
    const ref = attachedFile?.extractedText;
    const refName = attachedFile?.name;
    setPrompt("");
    clearAttachedFile();
    runBuildAttempt(
      captureAttempt(kind, kind === "edit" ? activeBuildId : null, {
        prompt: request,
        model: selectedModel,
        workspaceContext,
        extractedText: ref,
        fileName: refName,
        expectedVersion: kind === "edit" ? headVersion : null,
      })
    );
  };

  const handleRetryBuild = () => {
    if (!buildError?.attempt || sending) return;
    const stored = buildError.attempt;
    runBuildAttempt(
      captureAttempt(stored.kind, stored.buildId, {
        prompt: stored.prompt,
        model: stored.model,
        workspaceContext: stored.workspaceContext,
        extractedText: stored.extractedText,
        fileName: stored.fileName,
        expectedVersion: stored.expectedVersion,
        stored: stored.stored,
        checkHeadBeforeRetry: stored.checkHeadBeforeRetry,
      })
    );
  };

  // Save an unsaved first generation without generating again. Only this
  // initial save uses POST /chat/builds; a saved website is never updated
  // through it.
  const handleSaveDraft = async () => {
    if (!draftActive || sending) return;
    const attempt = captureAttempt("create", activeBuildId);
    const draft = draftSaveBody({
      prompt: artifact.prompt,
      files: artifact.files,
      modelUsed: artifact.modelUsed,
      title: artifact.title,
    });
    setSending(true);
    try {
      // Adoption lookup BEFORE every POST: a previous save may have landed
      // while its response was lost (the agent's initial save, or an earlier
      // attempt of this very save), and posting again would create a second
      // identical v1. Candidates are the title/prompt-matching list rows;
      // the adoptable one is a fetched v1 detail whose files exactly equal
      // the draft's. If the lookup itself fails, keep the draft and show a
      // retryable error rather than posting blindly — the retry re-checks.
      let adoptable = null;
      try {
        const listRes = await api.get("/chat/builds");
        if (!isCurrentAttempt(attempt)) return;
        const details = [];
        for (const row of draftCandidateRows(draft, listRes.data.builds || [])) {
          try {
            const r = await api.get(`/chat/builds/${row._id}`);
            details.push(r.data.build);
          } catch (e) {
            // Vanished between the list and the detail fetch: not adoptable,
            // but the other candidates can still be checked.
            if (e?.response?.status === 404) continue;
            throw e;
          }
          if (!isCurrentAttempt(attempt)) return;
        }
        adoptable = findAdoptableDraft(draft, details);
      } catch (e) {
        if (!isCurrentAttempt(attempt)) return;
        const info = describeAgentError(e);
        setBuildError({
          text: `Couldn't check whether this site was already saved, so nothing was posted again. Retry will check again first. (${info.text})`,
          retryable: true,
          code: info.code,
          status: info.status,
          draftAction: true,
          attempt: null,
        });
        toast.error("Couldn't check for an existing save", info.text);
        return;
      }
      if (adoptable) {
        dispatch(removeBuild(activeBuildId));
        dispatch(addBuild(adoptable));
        resetToLatestPreview();
        setBuildError(null);
        toast.success("Site saved", "Found the copy saved by your earlier attempt — no duplicate was created.");
        return;
      }
      const res = await api.post("/chat/builds", draft);
      if (!isCurrentAttempt(attempt)) return;
      const saved = res.data.build;
      if (!saved?._id || !saved?.files) {
        setBuildError({
          text: "The site could not be confirmed saved, so it is still unsaved here. Download it to keep a copy, then retry saving.",
          retryable: true,
          code: "BUILD_UNVERIFIED",
          status: 0,
          draftAction: true,
          attempt: null,
        });
        return;
      }
      dispatch(removeBuild(activeBuildId));
      dispatch(addBuild(saved));
      resetToLatestPreview();
      setBuildError(null);
      toast.success("Site saved", "Your account now keeps every version of this site.");
    } catch (err) {
      if (!isCurrentAttempt(attempt)) return;
      const info = describeAgentError(err);
      setBuildError({
        text: info.text,
        retryable: info.retryable,
        code: info.code,
        status: info.status,
        draftAction: true,
        attempt: null,
      });
      toast.error("Save failed", info.text);
    } finally {
      if (isCurrentAttempt(attempt)) setSending(false);
    }
  };

  const handleDiscardDraft = async () => {
    if (!draftActive) return;
    const ok = await confirm({
      title: "Discard unsaved site?",
      body: `“${artifact?.title || "This site"}” was generated but never saved. Discarding it removes this unsaved copy permanently — download it first if you need it.`,
      confirmLabel: "Discard unsaved site",
      tone: "danger",
    });
    if (!ok) return false;
    tokenRef.current += 1;
    setSending(false);
    dispatch(removeBuild(activeBuildId));
    return true;
  };

  const handleNewBuild = async () => {
    // Invalidate first-class even when already blank: the token bump plus
    // the selection-epoch bump from setActiveBuildId(null) mean a result
    // still in flight lands nowhere.
    if (draftActive) {
      const ok = await handleDiscardDraft();
      if (ok === false) return;
    } else {
      tokenRef.current += 1;
      setSending(false);
      setBuildError(null);
      dispatch(setActiveBuildId(null));
    }
    setViewVersion(null);
    setSnapshotBuild(null);
    inputRef.current?.focus();
  };

  const handleVersionChange = (value) => {
    const target = Number(value);
    if (!activeBuildId || draftActive || !Number.isInteger(target)) return;
    // A version switch supersedes any in-flight work for the old view.
    tokenRef.current += 1;
    setSending(false);
    setBuildError(null);
    if (target === headVersion) {
      setViewVersion(null);
      setSnapshotBuild(null);
      setVersionLoading(false);
      setActiveIdx(0);
      return;
    }
    const cached = versionsById[activeBuildId]?.[target];
    setViewVersion(target);
    setActiveIdx(0);
    if (cached) {
      setSnapshotBuild(cached);
      setVersionLoading(false);
      return;
    }
    setSnapshotBuild(null);
    setVersionLoading(true);
    const attempt = captureAttempt("edit", activeBuildId);
    api
      .get(`/chat/builds/${activeBuildId}/versions/${target}`)
      .then((r) => {
        if (!isCurrentAttempt(attempt)) return;
        dispatch(cacheBuildVersion(r.data.build));
        setSnapshotBuild(r.data.build);
        setActiveIdx(0);
      })
      .catch((e) => {
        if (!isCurrentAttempt(attempt)) return;
        const info = describeAgentError(e);
        setViewVersion(null);
        setBuildError({ text: info.text, retryable: false, code: info.code, status: info.status, attempt: null });
      })
      .finally(() => {
        if (isCurrentAttempt(attempt)) setVersionLoading(false);
      });
  };

  // Restore copies the viewed older version into a brand-new latest
  // version. Nothing is overwritten and no inference runs.
  const handleRestore = async () => {
    if (!activeBuildId || draftActive || latestView || sending) return;
    const attempt = captureAttempt("edit", activeBuildId, { expectedVersion: headVersion });
    setSending(true);
    try {
      const res = await api.post(`/chat/builds/${activeBuildId}/restore`, {
        expectedVersion: headVersion,
        version: viewVersion,
      });
      if (!isCurrentAttempt(attempt)) return;
      const saved = res.data.build;
      if (saved && saved.version === headVersion + 1 && saved.files) {
        dispatch(applySavedBuild(saved));
        resetToLatestPreview();
        setBuildError(null);
        toast.success("Version restored", `Version ${viewVersion} is now saved as version ${saved.version}.`);
      } else {
        setBuildError({
          text: "The restore could not be verified, so the latest version shown may be stale. Reload the latest version to check.",
          retryable: false,
          code: "BUILD_UNVERIFIED",
          status: 0,
          attempt: null,
          needsReload: true,
        });
      }
    } catch (err) {
      if (!isCurrentAttempt(attempt)) return;
      const info = describeAgentError(err);
      setBuildError({
        text: restoreFailureText(info),
        retryable: false,
        code: info.code,
        status: info.status,
        needsReload: restoreNeedsReload(info),
        attempt: null,
      });
      toast.error("Restore failed", info.text);
    } finally {
      if (isCurrentAttempt(attempt)) setSending(false);
    }
  };

  const handleReloadLatest = async () => {
    const targetId = buildError?.attempt?.buildId || activeBuildId;
    if (!targetId || draftActive || sending) return;
    const attempt = captureAttempt("edit", targetId);
    setSending(true);
    try {
      // Always refetch the head here: the activation load above skips a
      // cache whose version still equals the list row's, which is exactly
      // the stale case after an ambiguous failure that landed server-side.
      const res = await api.get(`/chat/builds/${targetId}`);
      if (!isCurrentAttempt(attempt) || !res.data.build) return;
      dispatch(applySavedBuild(res.data.build));
      resetToLatestPreview();
      setBuildError(null);
      toast.success("Latest version loaded", `Now viewing version ${res.data.build.version}.`);
    } catch (err) {
      if (!isCurrentAttempt(attempt)) return;
      const info = describeAgentError(err);
      setBuildError({
        text: `Couldn't reload the latest version. Your place is kept — try again when the service answers. (${info.text})`,
        retryable: true,
        code: info.code,
        status: info.status,
        attempt: null,
        needsReload: true,
      });
      toast.error("Reload failed", info.text);
    } finally {
      if (isCurrentAttempt(attempt)) setSending(false);
    }
  };


  const handleDownload = () => {
    if (!files.length) return;
    if (files.length === 1) {
      downloadBlob(files[0].content, files[0].name, mimeFor(files[0].name));
      return;
    }
    const html = files.find((f) => f.name === "index.html")?.content || "";
    const css = files.find((f) => f.name === "style.css")?.content || "";
    const js = files.find((f) => f.name === "script.js")?.content || "";
    const combined = /<html[\s>]/i.test(html)
      ? html
          .replace(/<\/head>/i, `<style>${css}</style></head>`)
          .replace(/<\/body>/i, `<script>${js}</script></body>`)
      : `<!DOCTYPE html><html><head><style>${css}</style></head><body>${html}<script>${js}</script></body></html>`;
    downloadBlob(combined, "site.html", "text/html");
  };

  const languageFor = (name = "") => {
    if (name.endsWith(".css")) return "css";
    if (name.endsWith(".js")) return "javascript";
    if (name.endsWith(".json")) return "json";
    return "html";
  };

  const deviceWidth = { desktop: "100%", tablet: "768px", mobile: "375px" }[device];
  const canGenerate =
    !!prompt.trim() &&
    !sending &&
    !draftActive &&
    (latestView || !savedSelection) &&
    !(savedSelection && latestView && editClassification.kind === "unsupported");

  // The attendance workspace is its own screen: it owns the snapshot, the
  // brief and the verification outcome, and it re-reads the snapshot from the
  // main process every time it is opened.
  if (attendanceOpen && ATTENDANCE_BRIDGE) {
    return (
      <DesktopAttendanceBuild
        bridge={ATTENDANCE_BRIDGE}
        onClose={() => setAttendanceOpen(false)}
      />
    );
  }

  if (dataOpen) {
    return (
      <div className="flex h-full min-h-0 flex-col bg-bg">
        <div className="flex items-center gap-3 border-b border-line px-4 py-2 text-[13px]">
          <button type="button" className="inline-flex h-7 items-center font-medium text-muted hover:text-ink" onClick={() => setDataOpen(false)}>Back to Website</button>
          <span className="text-subtle">/</span>
          <strong>Data app</strong>
        </div>
        <div className="min-h-0 flex-1">
          <DataApps workspaceContext={workspaceContext} contextBar={<ContextBar placement="below" />} />
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 flex-col bg-bg">
      {/* ── top bar ── */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-2 sm:px-4">
        <span className="text-[13px] font-semibold tracking-[-0.005em] text-ink">Build</span>
        <button type="button" onClick={() => setDataOpen(true)}
          className="h-7 rounded-[7px] border border-brass-line bg-brass-soft px-2.5 text-[11px] font-medium text-brass hover:bg-surface3">
          Data app
        </button>
        <span className="hidden min-w-0 flex-1 truncate text-[11.5px] text-subtle sm:block">
          {artifact
            ? `${files.length} file${files.length === 1 ? "" : "s"}${draftActive ? " · Unsaved" : ` · Version ${latestView ? headVersion : viewVersion}`}`
            : "AI website builder"}
        </span>
        {ATTENDANCE_BRIDGE && (
          <button
            type="button"
            data-testid="attendance-entry"
            onClick={() => setAttendanceOpen(true)}
            className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-[7px] border border-brass-line bg-brass-soft px-2.5 text-[11px] font-medium text-brass transition-colors duration-150 hover:bg-surface3 active:translate-y-px"
          >
            <HiOutlineFolderOpen className="h-3.5 w-3.5" aria-hidden="true" />
            Local attendance project
          </button>
        )}
        <span className="flex-1 sm:hidden" />

        {/* Model picker — the composer carries its own copy on small screens, so
            the top bar keeps only Preview/Code and the two view actions there. */}
        <div className="relative hidden sm:block" ref={modelMenuRef}>
          <button
            type="button"
            onClick={() => setModelMenuOpen((v) => !v)}
            aria-haspopup="true"
            aria-expanded={modelMenuOpen}
            aria-label={`Build model: ${currentModel?.label || "Auto"}`}
            className="flex h-7 items-center gap-1.5 rounded-[7px] border border-line bg-surface2 px-2.5 text-[11px] font-medium text-ink transition-colors hover:border-line-strong hover:bg-surface3"
            title="Choose model"
          >
            <HiOutlineBolt className="h-3 w-3 text-brass" aria-hidden="true" />
            <span className="max-w-[130px] truncate">{currentModel?.label || "Model"}</span>
            <HiOutlineChevronDown className="h-2.5 w-2.5 text-subtle" aria-hidden="true" />
          </button>

          {modelMenuOpen && models.length > 0 && (
            <div
              role="group"
              aria-label="Build model"
              className="absolute right-0 top-9 z-30 max-h-96 w-72 overflow-auto rounded-xl border border-line bg-elev p-1 shadow-float"
            >
              {models.map((m) => {
                const isActive = m.id === selectedModel;
                const editClass = classifyEditModel(m.id, {
                  models,
                  chatModels,
                  hasWorkspaceContext: Boolean(workspaceContext),
                });
                return (
                  <button
                    key={m.id}
                    type="button"
                    aria-pressed={isActive}
                    onClick={() => {
                      dispatch(setSelectedModel(m.id));
                      setModelMenuOpen(false);
                    }}
                    className={cx(
                      "w-full rounded-lg px-2.5 py-2 text-left transition-colors",
                      isActive ? "bg-brass-soft" : "hover:bg-surface2"
                    )}
                  >
                    <span className="flex items-center justify-between gap-2">
                      <span className="text-[11.5px] font-medium text-ink">{m.label}</span>
                      <Badge tone={tierTone(m.tier)}>{m.tier}</Badge>
                    </span>
                    <span className="mt-0.5 block text-[10.5px] leading-snug text-subtle">
                      {m.description}
                    </span>
                    {savedArtifact && editClass.kind === "hosted" && !workspaceContext && (
                      <span className="mt-0.5 block text-[10.5px] leading-snug text-warn">
                        Sends website source to {editClass.provider ? editClass.provider[0].toUpperCase() + editClass.provider.slice(1) : "the provider"}
                      </span>
                    )}
                    {savedArtifact && editClass.kind === "unsupported" && !workspaceContext && (
                      <span className="mt-0.5 block text-[10.5px] leading-snug text-subtle">
                        Can't edit a saved site with this model
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {/* Version picker — saved sites only; an unsaved draft has no versions yet. */}
        {savedArtifact && (
          <label className="flex items-center gap-1.5">
            <span className="micro hidden lg:inline">Version</span>
            <select
              aria-label="Website version"
              value={latestView ? headVersion : viewVersion}
              disabled={sending || versionLoading}
              onChange={(e) => handleVersionChange(e.target.value)}
              className="h-7 rounded-[7px] border border-line bg-surface2 px-1.5 text-[11px] font-medium text-ink outline-none transition-colors hover:border-line-strong focus:border-brass-line disabled:opacity-50"
            >
              {[...versionsList].reverse().map((v) => (
                <option key={v.version} value={v.version}>
                  {v.version === headVersion ? `Version ${v.version} · Latest` : `Version ${v.version}`}
                </option>
              ))}
            </select>
          </label>
        )}

        {/* Preview / Code */}
        {artifact && (
          <div className="flex items-center gap-0.5 rounded-lg border border-line bg-surface2 p-0.5">
            {[
              { id: "preview", label: "Preview", icon: HiOutlineEye },
              { id: "code", label: "Code", icon: HiOutlineCodeBracket },
            ].map((t) => {
              const Icon = t.icon;
              const isActive = tab === t.id;
              return (
                <button
                  key={t.id}
                  type="button"
                  onClick={() => setTab(t.id)}
                  className={cx(
                    "flex items-center gap-1.5 rounded-md px-2.5 py-1 text-[11px] font-medium transition-colors",
                    isActive ? "bg-brass text-brass-ink" : "text-muted hover:text-ink"
                  )}
                >
                  <Icon className="h-3 w-3" aria-hidden="true" />
                  {t.label}
                </button>
              );
            })}
          </div>
        )}

        {/* Device widths */}
        {artifact && tab === "preview" && (
          <div className="hidden items-center gap-0.5 rounded-lg border border-line bg-surface2 p-0.5 sm:flex">
            {DEVICES.map((d) => {
              const Icon = d.icon;
              const isActive = device === d.id;
              return (
                <button
                  key={d.id}
                  type="button"
                  onClick={() => setDevice(d.id)}
                  title={d.label}
                  aria-label={d.label}
                  aria-pressed={isActive}
                  className={cx(
                    "grid h-6 w-7 place-items-center rounded-md transition-colors",
                    isActive ? "bg-brass text-brass-ink" : "text-muted hover:text-ink"
                  )}
                >
                  <Icon className="h-3.5 w-3.5" />
                </button>
              );
            })}
          </div>
        )}

        {artifact && (
          <>
            <IconButton label="Reload preview" size="sm" onClick={() => setPreviewKey((k) => k + 1)}>
              <HiOutlineArrowPath className="h-3.5 w-3.5" />
            </IconButton>
            <IconButton label="Download as HTML" size="sm" onClick={handleDownload}>
              <HiOutlineArrowDownTray className="h-3.5 w-3.5" />
            </IconButton>
          </>
        )}
      </div>

      {/* ── unsaved draft banner ── */}
      {draftActive && (
        <div
          role="note"
          className="mx-3 mt-2 shrink-0 rounded-xl border border-brass-line bg-brass-soft px-4 py-3 sm:mx-4"
        >
          <p className="text-[13px] leading-relaxed text-ink">
            <strong>Unsaved site.</strong> This generated site was not saved to your account. Download it
            now if you need it — refreshing, signing out or switching accounts discards it. Editing is
            disabled until it is saved.
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            <Button variant="primary" size="sm" onClick={handleSaveDraft} disabled={sending}>
              Save unsaved site
            </Button>
            <Button variant="ghost" size="sm" onClick={handleDiscardDraft} disabled={sending}>
              Discard unsaved site
            </Button>
          </div>
        </div>
      )}

      {/* ── older version banner ── */}
      {savedArtifact && !latestView && (
        <div
          role="note"
          className="mx-3 mt-2 flex shrink-0 flex-wrap items-center gap-2 rounded-xl border border-line bg-surface2 px-4 py-2.5 sm:mx-4"
        >
          <p className="text-[12.5px] leading-relaxed text-ink">
            Viewing version {viewVersion}. Only the latest version (version {headVersion}) can be edited.
            {versionLoading ? " Loading…" : ""}
          </p>
          <span className="flex-1" />
          <Button variant="secondary" size="sm" onClick={handleRestore} disabled={sending || versionLoading}>
            Restore version {viewVersion}
          </Button>
          <Button variant="ghost" size="sm" onClick={() => handleVersionChange(headVersion)} disabled={sending}>
            Back to latest
          </Button>
        </div>
      )}

      {/* ── error banner (the last saved preview stays visible below) ── */}
      {buildError && (
        <div
          role="alert"
          className="mx-3 mt-2 shrink-0 rounded-xl border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-4 py-3 sm:mx-4"
        >
          <p className="text-[13px] leading-relaxed text-ink">{buildError.text}</p>
          {(buildError.draftAction || (buildError.attempt && buildError.retryable) || buildError.needsReload) && (
            <div className="mt-2 flex flex-wrap gap-2">
              {buildError.draftAction && (
                <Button variant="primary" size="sm" onClick={handleSaveDraft} disabled={sending}>
                  Retry save
                </Button>
              )}
              {buildError.attempt && buildError.retryable && (
                <Button variant="primary" size="sm" onClick={handleRetryBuild} disabled={sending}>
                  {buildError.attempt.kind === "edit" ? "Retry update" : "Retry"}
                </Button>
              )}
              {buildError.needsReload && (
                <Button variant="secondary" size="sm" onClick={handleReloadLatest} disabled={sending}>
                  Reload latest version
                </Button>
              )}
            </div>
          )}
        </div>
      )}

      {/* ── body ── */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {!artifact && !sending && (
          <div className="flex min-h-0 flex-1 flex-col items-center justify-center overflow-y-auto px-5 py-10 sm:px-8">
            <div className="mx-auto flex max-w-2xl flex-col items-center text-center">
              <span className="grid h-12 w-12 place-items-center rounded-xl border border-brass-line bg-brass-soft text-brass">
                <HiOutlineBolt className="h-5 w-5" aria-hidden="true" />
              </span>
              <p className="micro mt-5">Build</p>
              <h1 className="mt-2 font-display text-[clamp(2.2rem,4.6vw,3.1rem)] leading-[1.02] tracking-[-0.018em] text-ink">
                Describe it.
                <br />
                <span className="italic text-brass">Watch it ship.</span>
              </h1>
              <p className="mt-4 max-w-md text-[13px] leading-relaxed text-muted">
                The coding agent returns a complete single-page site — real copy, custom design,
                working code. Preview it here, refine with follow-ups, download when it's right.
              </p>

              <div className="mt-8 grid w-full gap-2 text-left sm:grid-cols-3">
                {EXAMPLES.map((example) => (
                  <button
                    key={example.text}
                    type="button"
                    onClick={() => {
                      setPrompt(example.text);
                      inputRef.current?.focus();
                    }}
                    className="group rounded-xl border border-line bg-surface px-3 py-3 text-left transition-colors duration-150 hover:border-line-strong hover:bg-surface2"
                  >
                    <span className="micro text-[9.5px]">{example.label}</span>
                    <span className="mt-1 block text-[11.5px] leading-snug text-muted group-hover:text-ink">
                      {example.text}
                    </span>
                  </button>
                ))}
              </div>

              <p className="mt-6 inline-flex items-center gap-2 text-[11px] text-subtle">
                <Dot tone="ok" />
                Model:
                <span className="mono text-muted">{currentModel?.label || "Auto"}</span>
              </p>
            </div>
          </div>
        )}

        {sending && !artifact && (
          <div className="flex min-h-0 flex-1 items-center justify-center">
            <LoadingAnimation />
          </div>
        )}

        {artifact && tab === "preview" && (
          <div className="relative flex min-h-0 flex-1 flex-col bg-surface2">
            <div
              className="pointer-events-none absolute inset-0 opacity-40"
              aria-hidden="true"
              style={{
                backgroundImage:
                  "radial-gradient(circle at 1px 1px, var(--border-strong) 1px, transparent 0)",
                backgroundSize: "22px 22px",
              }}
            />
            <div className="relative flex min-h-0 flex-1 items-center justify-center overflow-auto p-3 sm:p-6">
              <motion.div
                key={device}
                initial={{ opacity: 0, scale: 0.985 }}
                animate={{ opacity: 1, scale: 1 }}
                transition={{ duration: 0.2 }}
                style={{
                  width: deviceWidth,
                  maxWidth: "100%",
                  height: device === "desktop" ? "100%" : "812px",
                  maxHeight: "100%",
                }}
                className="relative min-h-0 overflow-hidden rounded-xl border border-line-strong bg-white shadow-float"
              >
                <iframe
                  key={previewKey}
                  title="Site preview"
                  srcDoc={previewDoc}
                  onLoad={() => setPreviewReady(true)}
                  className="h-full w-full border-none bg-white"
                  // No allow-same-origin: the page is LLM-generated, and with it
                  // the iframe shares this app's origin and can call the API with
                  // the viewer's session cookie (defect S7). Cost: the preview
                  // has no localStorage/cookies of its own.
                  sandbox="allow-scripts allow-forms"
                />

                {/* The generated page owns its own loading time (webfonts, images).
                    Without this the device frame shows a white void until the
                    document paints. */}
                {!previewReady && (
                  <div className="absolute inset-0 z-10 grid place-items-center bg-surface2">
                    <Skeleton className="absolute inset-0 h-full w-full rounded-none" />
                    <span className="micro relative z-10">Loading preview</span>
                  </div>
                )}
              </motion.div>
            </div>
          </div>
        )}

        {artifact && tab === "code" && (
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <div className="scroll-none flex shrink-0 overflow-x-auto border-b border-line bg-elev">
              {files.map((f, idx) => {
                const isActive = activeIdx === idx;
                return (
                  <button
                    key={f.name}
                    type="button"
                    onClick={() => setActiveIdx(idx)}
                    className={cx(
                      "relative shrink-0 whitespace-nowrap border-r border-line px-4 py-2.5 text-[11px] font-medium transition-colors",
                      isActive ? "text-ink" : "text-subtle hover:text-muted"
                    )}
                  >
                    {f.name}
                    {isActive && (
                      <span className="absolute inset-x-0 bottom-0 h-[2px] bg-brass" aria-hidden="true" />
                    )}
                  </button>
                );
              })}
            </div>
            <div className="min-h-0 flex-1">
              <Suspense fallback={<div className="h-full w-full bg-code" aria-hidden="true" />}>
                <CodeEditor language={languageFor(activeFile?.name)} value={activeFile?.content || ""} />
              </Suspense>
            </div>
          </div>
        )}
      </div>

      {/* ── prompt ── */}
      <div className="shrink-0 border-t border-line bg-bg px-3 pb-3 pt-2.5 sm:px-4">
        <div className="mx-auto max-w-3xl">
          <ContextBar className="mb-2" />
          {workspaceContext && <p className="mb-2 text-xs text-muted">Selected context uses local inference only.</p>}
          {hostedNotice && (
            <p
              role="note"
              className="mb-2 rounded-lg border border-brass-line bg-brass-soft px-3 py-2 text-[12px] leading-relaxed text-ink"
            >
              {hostedNotice}
            </p>
          )}
          {unsupportedNotice && (
            <p
              role="alert"
              className="mb-2 rounded-lg border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-3 py-2 text-[12px] leading-relaxed text-ink"
            >
              {unsupportedNotice}
            </p>
          )}
          <AnimatePresence>
            {sending && artifact && (
              <motion.div
                initial={{ opacity: 0, y: 6 }}
                animate={{ opacity: 1, y: 0 }}
                exit={{ opacity: 0 }}
                className="mb-2"
              >
                <LoadingAnimation compact />
              </motion.div>
            )}
          </AnimatePresence>

          <form
            onSubmit={(event) => {
              event.preventDefault();
              handleGenerate();
            }}
            className="rounded-2xl border border-line-strong bg-surface px-3 pb-2 pt-2.5 shadow-card transition-colors focus-within:border-brass-line focus-within:ring-[3px] focus-within:ring-brass-soft"
          >
            {attachedFile && (
              <div className="mb-2 flex items-center gap-2.5 rounded-lg border border-line bg-surface2 px-2.5 py-2">
                <HiOutlineDocumentText
                  className={cx(
                    "h-5 w-5 shrink-0",
                    attachedFile.fileType === "pptx" ? "text-warn" : "text-danger"
                  )}
                  aria-hidden="true"
                />
                <div className="min-w-0 flex-1">
                  <p className="truncate text-[12px] text-ink">{attachedFile.name}</p>
                  <p className="mono text-[10px] text-subtle">
                    {attachedFile.uploading
                      ? "Extracting text…"
                      : `${Math.ceil((attachedFile.size || 0) / 1024)} KB · ${attachedFile.extractedText?.length || 0} chars`}
                  </p>
                </div>
                <IconButton label="Remove attached file" size="sm" onClick={clearAttachedFile}>
                  <HiOutlineXMark className="h-3.5 w-3.5" />
                </IconButton>
              </div>
            )}

            <textarea
              ref={inputRef}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey) {
                  e.preventDefault();
                  handleGenerate();
                }
              }}
              placeholder={
                draftActive
                  ? "Save the unsaved site above before editing it."
                  : savedSelection && !latestView
                    ? `Only the latest version (version ${headVersion}) can be edited — go back to it to update this site.`
                    : savedSelection
                      ? "Describe the change to this site — e.g. 'change the hero title'"
                      : "Describe the website you want to build…"
              }
              aria-label="Build prompt"
              rows={2}
              disabled={sending || draftActive}
              className="scroll-none block max-h-[160px] min-h-[48px] w-full resize-none bg-transparent px-0.5 pb-2 text-[14px] leading-relaxed text-ink outline-none placeholder:text-subtle disabled:opacity-60"
            />

            <div className="flex items-center gap-1.5">
              <input
                ref={fileInputRef}
                type="file"
                accept=".pdf,.pptx,.ppt,application/pdf,application/vnd.openxmlformats-officedocument.presentationml.presentation,application/vnd.ms-powerpoint"
                className="hidden"
                onChange={handleUpload}
              />
              <IconButton
                label="Attach a PDF or PPTX as reference"
                size="md"
                onClick={() => fileInputRef.current?.click()}
              >
                <HiOutlinePaperClip className="h-4 w-4" />
              </IconButton>
              {/* Mobile model choice: the top-bar menu is desktop-only, so
                  small screens pick here — including a supported edit model. */}
              <label className="min-w-0 flex-1 sm:hidden">
                <span className="sr-only">{savedArtifact ? "Edit model" : "Build model"}</span>
                <select
                  aria-label={savedArtifact ? "Edit model" : "Build model"}
                  value={selectedModel}
                  onChange={(e) => dispatch(setSelectedModel(e.target.value))}
                  disabled={sending}
                  className="h-8 w-full truncate rounded-[7px] border border-line bg-surface2 px-1.5 text-[11px] text-ink outline-none focus:border-brass-line disabled:opacity-50"
                >
                  {models.length === 0 && <option value={selectedModel}>Auto</option>}
                  {models.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.label}
                    </option>
                  ))}
                </select>
              </label>
              <span className="hidden truncate text-[10.5px] text-subtle sm:block">
                Model <span className="text-muted">{currentModel?.label || "Auto"}</span>
              </span>

              <div className="hidden flex-1 sm:block" />

              {artifact && (
                <Button variant="ghost" size="sm" onClick={handleNewBuild}>
                  New build
                </Button>
              )}
              <button
                type="submit"
                disabled={!canGenerate}
                className={cx(
                  "inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg px-3 text-[11.5px] font-semibold transition-colors duration-150",
                  canGenerate
                    ? "bg-brass text-brass-ink shadow-[0_1px_0_rgba(255,255,255,.18)_inset] hover:bg-brass-hover active:translate-y-px"
                    : "bg-surface2 text-subtle"
                )}
              >
                <HiOutlineArrowUp className="h-3.5 w-3.5" aria-hidden="true" />
                {draftActive ? "Save site first" : savedSelection || artifact ? "Update site" : "Generate"}
              </button>
            </div>
          </form>
        </div>
      </div>
    </div>
  );
}

function tierTone(tier) {
  switch (tier) {
    case "premium":
      return "brass";
    case "fast":
      return "ok";
    case "budget":
      return "warn";
    default:
      return "neutral";
  }
}

function mimeFor(name = "") {
  if (name.endsWith(".css")) return "text/css";
  if (name.endsWith(".js")) return "application/javascript";
  if (name.endsWith(".json")) return "application/json";
  return "text/html";
}

function downloadBlob(content, filename, mime) {
  const blob = new Blob([content], { type: mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
