import { Suspense, lazy, useEffect, useMemo, useRef, useState } from "react";
import { useSelector } from "react-redux";
import { useWorkspaceDispatch } from "../store";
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
import {
  setModels,
  setSelectedModel,
  addBuild,
  cacheBuild,
  setActiveBuildId,
} from "../slices/builderSlice";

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
  const { models, selectedModel, activeBuildId, buildsById } = useSelector((s) => s.builder);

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
  // Desktop-only: the local attendance workspace replaces the Build body while
  // it is open. Web never sets this because the entry does not exist there.
  const [attendanceOpen, setAttendanceOpen] = useState(false);
  const inputRef = useRef(null);
  const modelMenuRef = useRef(null);
  const fileInputRef = useRef(null);

  // The active artifact comes from the cache. `null` means empty state.
  const artifact = activeBuildId ? buildsById[activeBuildId] : null;
  const files = artifact?.files || [];
  const activeFile = files[activeIdx];

  // Fetch model list once on mount. Cached in Redux so switching views
  // doesn't refetch.
  useEffect(() => {
    if (models.length > 0) return;
    api
      .get("/agent/models")
      .then((r) => dispatch(setModels(r.data.models || [])))
      .catch((e) => console.warn("failed to load models:", e.message));
  }, [dispatch, models.length]);

  // If activeBuildId is set but we don't have its files cached, fetch.
  // Happens when the user clicks a session in the sidebar list.
  useEffect(() => {
    if (!activeBuildId) return;
    if (buildsById[activeBuildId]?.files) return;
    api
      .get(`/chat/builds/${activeBuildId}`)
      .then((r) => {
        dispatch(cacheBuild(r.data.build));
        setActiveIdx(0);
        setTab("preview");
        setPreviewKey((k) => k + 1);
      })
      .catch((e) => console.warn("failed to load build:", e.message));
  }, [activeBuildId, buildsById, dispatch]);

  // Close model dropdown on outside click.
  useEffect(() => {
    if (!modelMenuOpen) return undefined;
    const onClick = (e) => {
      if (modelMenuRef.current && !modelMenuRef.current.contains(e.target)) {
        setModelMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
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

  const handleGenerate = async () => {
    if (!prompt.trim() || sending) return;
    const request = prompt.trim();
    const ref = attachedFile?.extractedText;
    const refName = attachedFile?.name;
    setPrompt("");
    clearAttachedFile();
    setSending(true);
    try {
      const res = await api.post("/agent/run", {
        prompt: request,
        workspaceContext,
        agent: "coding",
        model: selectedModel,
        ...(ref ? { extractedText: ref, fileName: refName } : {}),
      });
      const gen = res.data.artifacts?.[0];
      const buildId = res.data.buildId;
      if (gen && gen.files?.length && buildId) {
        // Fresh generation was auto-saved server-side. Add to Redux + activate.
        dispatch(
          addBuild({
            _id: buildId,
            title: request.slice(0, 60),
            prompt: request,
            modelUsed: gen.modelUsed || selectedModel,
            files: gen.files,
            createdAt: new Date().toISOString(),
            updatedAt: new Date().toISOString(),
          })
        );
        setActiveIdx(0);
        setTab("preview");
        setPreviewKey((k) => k + 1);
        // A fresh success makes an earlier failure for this view stale.
        setBuildError(null);
      } else if (gen && gen.files?.length) {
        // Save failed server-side but generation worked. Show ephemerally.
        dispatch(
          addBuild({
            _id: `local-${Date.now()}`,
            title: request.slice(0, 60),
            prompt: request,
            modelUsed: gen.modelUsed || selectedModel,
            files: gen.files,
            _ephemeral: true,
          })
        );
        setActiveIdx(0);
        setTab("preview");
        setPreviewKey((k) => k + 1);
        setBuildError(null);
      } else {
        setBuildError({
          text: "The model answered, but it produced no code. Try being more specific about the site you want.",
          retryable: true,
          code: "NO_CODE",
          prompt: request,
          model: selectedModel,
          workspaceContext,
          fileName: ref ? refName : undefined,
          extractedText: ref,
          stored: true,
        });
      }
    } catch (err) {
      const info = describeAgentError(err);
      setBuildError({
        text: info.text,
        retryable: info.retryable,
        code: info.code,
        status: info.status,
        stored: info.stored,
        // The retry needs the same request that just failed. `request`,
        // `ref` and `refName` are declared above `try`, so they are in scope.
        prompt: request,
        model: selectedModel,
        workspaceContext,
        fileName: ref ? refName : undefined,
        extractedText: ref,
      });
      toast.error("Generation failed", info.text);
    } finally {
      setSending(false);
      inputRef.current?.focus();
    }
  };

  const handleRetryBuild = async () => {
    if (!buildError) return;
    const attempt = buildError;
    setSending(true);
    try {
      // `/agent/run` stores the prompt unless `retry: true`, and the error
      // says whether the failed attempt already stored it.
      const res = await api.post("/agent/run", {
        prompt: attempt.prompt,
        workspaceContext: attempt.workspaceContext,
        agent: "coding",
        model: attempt.model || selectedModel,
        // A document-backed build must send its reference material again:
        // `extractedText` is what carried the file into the first attempt,
        // and `/agent/run` accepts it (`agent/schemas.js` runBodySchema).
        ...(attempt.extractedText
          ? { extractedText: attempt.extractedText, fileName: attempt.fileName }
          : {}),
        ...(attempt.stored ? { retry: true } : {}),
      });
      const gen = res.data.artifacts?.[0];
      const buildId = res.data.buildId;
      if (gen?.files?.length) {
        // Same persistence rules as a fresh generate: prefer the server's id,
        // fall back to a local one when the save failed.
        dispatch(
          addBuild({
            _id: buildId || `local-${Date.now()}`,
            title: attempt.prompt.slice(0, 60),
            prompt: attempt.prompt,
            modelUsed: gen.modelUsed || attempt.model || selectedModel,
            files: gen.files,
            ...(buildId
              ? { createdAt: new Date().toISOString(), updatedAt: new Date().toISOString() }
              : { _ephemeral: true }),
          })
        );
        setActiveIdx(0);
        setTab("preview");
        setPreviewKey((k) => k + 1);
        setBuildError(null);
      } else {
        // A 200 with no files is still a failure. Keep the panel rather than
        // clearing it and leaving the user with nothing.
        setBuildError({
          ...attempt,
          text: "The model answered, but it produced no code. Try being more specific about the site you want.",
          retryable: true,
          code: "NO_CODE",
          status: 0,
          // The agent answered this attempt, so a retry must not store the
          // prompt twice. Builds send no conversationId, so nothing is stored
          // for them either way — this stays true-shaped on purpose, so it
          // remains correct if builds ever start saving their prompt.
          stored: true,
        });
      }
    } catch (err) {
      const info = describeAgentError(err);
      setBuildError({ ...attempt, text: info.text, retryable: info.retryable, code: info.code, status: info.status, stored: info.stored });
      toast.error("Retry failed", info.text);
    } finally {
      setSending(false);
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
  const canGenerate = !!prompt.trim() && !sending;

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
          {artifact ? `${files.length} file${files.length === 1 ? "" : "s"}` : "AI website builder"}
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
            className="flex h-7 items-center gap-1.5 rounded-[7px] border border-line bg-surface2 px-2.5 text-[11px] font-medium text-ink transition-colors hover:border-line-strong hover:bg-surface3"
            title="Choose model"
          >
            <HiOutlineBolt className="h-3 w-3 text-brass" aria-hidden="true" />
            <span className="max-w-[130px] truncate">{currentModel?.label || "Model"}</span>
            <HiOutlineChevronDown className="h-2.5 w-2.5 text-subtle" aria-hidden="true" />
          </button>

          {modelMenuOpen && models.length > 0 && (
            <div className="absolute right-0 top-9 z-30 max-h-96 w-72 overflow-auto rounded-xl border border-line bg-elev p-1 shadow-float">
              {models.map((m) => {
                const isActive = m.id === selectedModel;
                return (
                  <button
                    key={m.id}
                    type="button"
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
                  </button>
                );
              })}
            </div>
          )}
        </div>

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

        {buildError && (
          <div className="mx-3 mb-2 rounded-xl border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-4 py-3 sm:mx-6">
            <p className="text-[13px] leading-relaxed text-ink">{buildError.text}</p>
            {buildError.retryable && (
              <button
                type="button"
                onClick={handleRetryBuild}
                disabled={sending}
                className="mt-2 text-[12px] font-medium text-danger underline underline-offset-2 disabled:opacity-50"
              >
                Retry
              </button>
            )}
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
                artifact
                  ? "Refine or rebuild — e.g. 'add a testimonials section' or 'make the hero more dramatic'"
                  : "Describe the website you want to build…"
              }
              aria-label="Build prompt"
              rows={2}
              disabled={sending}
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
              <span className="hidden truncate text-[10.5px] text-subtle sm:block">
                Model <span className="text-muted">{currentModel?.label || "Auto"}</span>
              </span>

              <div className="flex-1" />

              {artifact && (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => {
                    dispatch(setActiveBuildId(null));
                    inputRef.current?.focus();
                  }}
                >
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
                {artifact ? "Regenerate" : "Generate"}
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
