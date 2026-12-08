import { Suspense, lazy, useEffect, useMemo, useState } from "react";
import { motion } from "framer-motion";
import {
  HiOutlineCheck,
  HiOutlineClipboardDocument,
  HiOutlineCodeBracket,
  HiOutlineEye,
  HiOutlineSquare2Stack,
  HiOutlineXMark,
} from "react-icons/hi2";
import { Skeleton, cx } from "../ui/primitives";

const CodeEditor = lazy(() => import("../ui/CodeEditor"));

export default function ArtifactPanel({ artifact }) {
  const [activeIdx, setActiveIdx] = useState(0);
  const [tab, setTab] = useState("code"); // code | preview
  const [showMobile, setShowMobile] = useState(false);
  const [copied, setCopied] = useState(false);
  const [previewReady, setPreviewReady] = useState(false);

  const files = artifact?.files || [];
  const activeFile = files[activeIdx];

  const htmlFile = files.find((f) => f.name === "index.html")?.content || "";
  const cssFile = files.find((f) => f.name === "style.css")?.content || "";
  const jsFile = files.find((f) => f.name === "script.js")?.content || "";
  const canPreview = !!htmlFile;

  // A generated "index.html" is usually a complete document. Re-wrapping it in
  // another <html><body> nests one document inside another and drops the
  // original head, so use it as-is and only splice in the sibling assets.
  const previewDoc = useMemo(() => {
    if (!htmlFile) return "";
    if (/<html[\s>]/i.test(htmlFile)) {
      return htmlFile
        .replace(/<\/head>/i, `<style>${cssFile}</style></head>`)
        .replace(/<\/body>/i, `<script>${jsFile}</script></body>`);
    }
    return `<!DOCTYPE html><html><head><style>${cssFile}</style></head><body>${htmlFile}<script>${jsFile}</script></body></html>`;
  }, [htmlFile, cssFile, jsFile]);

  useEffect(() => {
    setPreviewReady(false);
  }, [previewDoc]);

  if (!artifact || !files.length) return null;

  const activeContent = activeFile?.content || "";

  const copy = async () => {
    await navigator.clipboard.writeText(activeContent);
    setCopied(true);
    setTimeout(() => setCopied(false), 1600);
  };

  // Extracted so the same panel renders inline on desktop and in the mobile overlay
  const panelContent = (onClose) => (
    <>
      <div className="flex shrink-0 items-center gap-2 border-b border-line bg-surface2 px-3 py-2">
        <span className="grid h-6 w-6 shrink-0 place-items-center rounded-md border border-brass-line bg-brass-soft text-brass">
          <HiOutlineSquare2Stack className="h-3 w-3" aria-hidden="true" />
        </span>
        <span className="min-w-0 truncate text-[11px] uppercase tracking-[0.1em] text-subtle">
          Artifact
        </span>
        <span className="mono text-[10.5px] text-subtle">
          {files.length} file{files.length === 1 ? "" : "s"}
        </span>
        <div className="flex-1" />
        <button
          type="button"
          onClick={copy}
          className={cx(
            "inline-flex h-6 items-center gap-1.5 rounded-md border px-2 text-[10.5px] font-medium transition-colors",
            copied
              ? "border-line bg-surface text-ok"
              : "border-line bg-surface text-muted hover:border-line-strong hover:text-ink"
          )}
        >
          {copied ? (
            <HiOutlineCheck className="h-3 w-3" aria-hidden="true" />
          ) : (
            <HiOutlineClipboardDocument className="h-3 w-3" aria-hidden="true" />
          )}
          {copied ? "Copied" : "Copy"}
        </button>
        {onClose && (
          <button
            type="button"
            onClick={onClose}
            aria-label="Close artifact"
            title="Close artifact"
            className="grid h-6 w-6 place-items-center rounded-md text-muted transition-colors hover:bg-surface3 hover:text-ink"
          >
            <HiOutlineXMark className="h-3.5 w-3.5" />
          </button>
        )}
      </div>

      {canPreview && (
        <div className="flex shrink-0 items-center gap-0.5 border-b border-line bg-surface px-2 py-1.5">
          {[
            { id: "code", label: "Code", icon: HiOutlineCodeBracket },
            { id: "preview", label: "Preview", icon: HiOutlineEye },
          ].map((t) => {
            const Icon = t.icon;
            const isActive = tab === t.id;
            return (
              <button
                key={t.id}
                type="button"
                onClick={() => setTab(t.id)}
                className={cx(
                  "inline-flex h-6 items-center gap-1.5 rounded-md px-2 text-[10.5px] font-medium transition-colors",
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

      {tab === "code" && (
        <div className="scroll-none flex shrink-0 overflow-x-auto border-b border-line bg-elev">
          {files.map((f, idx) => {
            const isActive = activeIdx === idx;
            return (
              <button
                key={f.name}
                type="button"
                onClick={() => setActiveIdx(idx)}
                className={cx(
                  "relative shrink-0 whitespace-nowrap border-r border-line px-3 py-1.5 text-[10.5px] font-medium transition-colors",
                  isActive ? "text-ink" : "text-subtle hover:text-muted"
                )}
              >
                {f.name}
                {isActive && <span className="absolute inset-x-0 bottom-0 h-[2px] bg-brass" aria-hidden="true" />}
              </button>
            );
          })}
        </div>
      )}

      <div className="min-h-0 flex-1 overflow-hidden">
        {tab === "preview" && canPreview ? (
          <motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.25 }} className="relative h-full">
            <iframe
              title="Artifact preview"
              srcDoc={previewDoc}
              onLoad={() => setPreviewReady(true)}
              className="h-full w-full border-none bg-white"
              // Generated code: never share this app's origin (defect S7).
              sandbox="allow-scripts allow-forms"
            />
            {!previewReady && (
              <div className="absolute inset-0 z-10 grid place-items-center bg-surface2">
                <Skeleton className="absolute inset-0 h-full w-full rounded-none" />
                <span className="micro relative z-10">Loading preview</span>
              </div>
            )}
          </motion.div>
        ) : (
          <Suspense fallback={<div className="h-full w-full bg-code" aria-hidden="true" />}>
            <CodeEditor
              language={activeFile?.name.endsWith(".css") ? "css" : activeFile?.name.endsWith(".js") ? "javascript" : "html"}
              value={activeContent}
            />
          </Suspense>
        )}
      </div>
    </>
  );

  return (
    <>
      {/* Desktop — inline panel */}
      <div className="mt-3 hidden h-[380px] flex-col overflow-hidden rounded-xl border border-line bg-surface shadow-card lg:flex">
        {panelContent()}
      </div>

      {/* Mobile — compact trigger instead of a cramped inline editor */}
      <button
        type="button"
        onClick={() => setShowMobile(true)}
        className="mt-3 inline-flex items-center gap-1.5 rounded-full border border-brass-line bg-brass-soft px-3 py-1.5 text-[11px] font-medium text-brass transition-colors hover:bg-surface3 lg:hidden"
      >
        <HiOutlineCodeBracket className="h-3.5 w-3.5" aria-hidden="true" />
        View code
        <span className="mono text-[10px] opacity-70">({files.length})</span>
      </button>

      {/* Mobile — fullscreen overlay */}
      {showMobile && (
        <div className="fixed inset-0 z-[65] flex flex-col bg-bg p-2 lg:hidden">
          <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-line bg-surface">
            {panelContent(() => setShowMobile(false))}
          </div>
        </div>
      )}
    </>
  );
}
