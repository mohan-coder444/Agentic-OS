import { useState } from "react";
import {
  HiOutlineCloudArrowDown,
  HiOutlineExclamationTriangle,
  HiOutlineTrash,
  HiOutlineXCircle,
} from "react-icons/hi2";
import { Badge, Button, EmptyState, Input, Skeleton, cx } from "../ui/primitives";
import { useConfirm } from "../ui/confirm";
import { deleteDownloadBody, downloadRowState, errorText, hfTokenNotice } from "../ui/cookbookModels";
import { isDesktop } from "../ui/desktopBridge";

function fmtBytes(b) {
  if (!b || b <= 0) return "—";
  if (b >= 1073741824) return `${(b / 1073741824).toFixed(2)} GB`;
  if (b >= 1048576) return `${(b / 1048576).toFixed(1)} MB`;
  return `${Math.round(b / 1024)} KB`;
}

function fmtSpeed(bps) {
  if (!bps || bps <= 0) return "—";
  return `${fmtBytes(bps)}/s`;
}

function fmtEta(s) {
  if (s == null || s < 0) return "—";
  if (s < 60) return `${Math.round(s)}s left`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${Math.round(s % 60)}s left`;
  return `${Math.floor(m / 60)}h ${m % 60}m left`;
}

function Status({ status }) {
  const tone =
    status === "error" || status === "cancelled"
      ? "text-danger"
      : status === "done"
        ? "text-ok"
        : "text-brass";
  return (
    <span className={cx("inline-flex items-center gap-1.5 text-[11px] font-medium", tone)}>
      <span
        className={cx(
          "h-1.5 w-1.5 rounded-full",
          status === "error" || status === "cancelled"
            ? "bg-danger"
            : status === "done"
              ? "bg-ok"
              : "bg-brass"
        )}
        aria-hidden="true"
      />
      {status}
    </span>
  );
}

export default function DownloadsTab({
  downloads,
  storageBytes,
  tokenOk,
  onRefresh,
  onStop,
  onDelete,
  onDownload,
}) {
  const confirm = useConfirm();
  const tokenNotice = hfTokenNotice(isDesktop());
  const [customRepo, setCustomRepo] = useState("");
  const [customFilter, setCustomFilter] = useState("*Q4_K_M*");

  const submitCustom = () => {
    const v = customRepo
      .trim()
      .replace(/^https?:\/\/(www\.)?huggingface\.co\//, "")
      .replace(/\/tree\/.*$/, "")
      .replace(/\/blob\/.*$/, "")
      .replace(/\/$/, "");
    if (/^[A-Za-z0-9][A-Za-z0-9._-]*\/[A-Za-z0-9][A-Za-z0-9._-]*$/.test(v)) {
      onDownload(v, customFilter.trim() || undefined);
      setCustomRepo("");
    }
  };

  const pct = (j) => {
    if (j.status === "done") return 100;
    if (j.bytes_total > 0 && j.bytes_done != null) {
      return Math.min(100, Math.round((j.bytes_done / j.bytes_total) * 100));
    }
    return 0;
  };

  const gb = (b) => (b >= 1073741824 ? `${(b / 1073741824).toFixed(2)} GB` : fmtBytes(b));

  const handleDelete = async (j) => {
    const ok = await confirm({
      title: "Delete downloaded files?",
      body: deleteDownloadBody(j.repo_id),
      confirmLabel: "Delete",
      tone: "danger",
    });
    if (ok) onDelete(j.repo_id);
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="max-w-2xl text-[11.5px] leading-relaxed text-subtle">
          Download and Run job history (survives restarts). Partial files resume on retry.
          {storageBytes > 0 && (
            <span className="text-muted">
              {" "}
              · <span className="mono">{gb(storageBytes)}</span> stored locally
            </span>
          )}
        </p>
        <Button size="sm" onClick={onRefresh}>
          Refresh
        </Button>
      </div>

      {!tokenOk && (
        <div className="flex items-start gap-2 rounded-lg border border-line bg-surface px-3 py-2 text-[11px] leading-relaxed text-warn">
          <HiOutlineExclamationTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span>
            {tokenNotice.before}
            <span className="mono">HF_TOKEN=hf_…</span> to{" "}
            <span className="mono">{tokenNotice.envFile}</span>
            {tokenNotice.after}
          </span>
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2">
        <Input
          value={customRepo}
          onChange={(e) => setCustomRepo(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && submitCustom()}
          placeholder="Paste HF repo or URL, e.g. bartowski/arcee-ai_Trinity-Nano-Preview-GGUF"
          aria-label="HuggingFace repo"
          className="mono min-w-[220px] flex-1"
        />
        <Input
          value={customFilter}
          onChange={(e) => setCustomFilter(e.target.value)}
          title="Only download matching files (GGUF repos hold many quants — Q4_K_M fits 6GB VRAM)"
          aria-label="File filter"
          placeholder="*Q4_K_M*"
          className="mono w-[132px]"
        />
        <Button variant="primary" onClick={submitCustom}>
          Download
        </Button>
      </div>

      {downloads.length === 0 ? (
        <EmptyState
          icon={HiOutlineCloudArrowDown}
          title="No downloads yet"
          body="Pick a model in Scan and press Download or Run — jobs and progress land here."
        />
      ) : (
        <div className="flex flex-col gap-2">
          {downloads.map((j) => {
            const row = downloadRowState(j);
            const active = row.badge === "running";
            const p = pct(j);
            const sizeLine =
              j.bytes_total > 0
                ? `${gb(j.bytes_done || 0)} of ${gb(j.bytes_total)}`
                : j.bytes_done > 0
                  ? `${gb(j.bytes_done)} downloaded`
                  : "";
            return (
              <div key={j.job_id} className="rounded-xl border border-line bg-surface p-3">
                <div className="flex flex-wrap items-center gap-2">
                  <Badge tone={j.kind === "serve" ? "brass" : "neutral"}>
                    {j.kind === "serve" ? "Run" : "Download"}
                  </Badge>
                  <span
                    className="mono min-w-[140px] flex-1 truncate text-[11.5px] text-ink"
                    title={j.repo_id}
                  >
                    {j.repo_id}
                  </span>
                  {sizeLine && <span className="mono text-[11px] text-muted">{sizeLine}</span>}
                  {row.badge === "no-local-copy" && <Badge tone="neutral">no local copy</Badge>}
                  <Status status={j.status} />
                  {active ? (
                    <Button size="xs" variant="danger" icon={HiOutlineXCircle} onClick={() => onStop(j.job_id)}>
                      Stop
                    </Button>
                  ) : (
                    <Button
                      size="xs"
                      variant="ghost"
                      icon={HiOutlineTrash}
                      disabled={!row.canDelete}
                      onClick={() => handleDelete(j)}
                    >
                      Delete
                    </Button>
                  )}
                </div>

                {row.note && <div className="mt-2 text-[11px] text-subtle">{row.note}</div>}

                {row.showProgress && (
                  <div className="mt-2.5 flex flex-col gap-1.5">
                    <div className="h-1.5 overflow-hidden rounded-full bg-surface2">
                      <div
                        className={cx(
                          "h-full rounded-full transition-all duration-300",
                          j.status === "done" ? "bg-ok" : "bg-brass"
                        )}
                        style={{ width: `${p}%` }}
                      />
                    </div>
                    <div className="flex flex-wrap gap-x-4 gap-y-0.5 text-[10.5px] text-subtle">
                      <span className="mono">
                        {p}% · {fmtBytes(j.bytes_done)} / {fmtBytes(j.bytes_total)}
                      </span>
                      {active && <span className="mono">↓ {fmtSpeed(j.speed_bps)}</span>}
                      {active && <span>{fmtEta(j.eta_s)}</span>}
                      {j.current_file && active && (
                        <span className="mono max-w-[240px] truncate" title={j.current_file}>
                          {j.current_file.split("/").pop()}
                        </span>
                      )}
                      {j.files_total > 0 && (
                        <span className="mono">
                          file {j.files_done || 0}/{j.files_total}
                        </span>
                      )}
                      {j.ollama_name && (
                        <span className="mono text-ok">→ {j.ollama_name} (in Running)</span>
                      )}
                      {!j.ollama_name && j.run_note && <span className="text-warn">{j.run_note}</span>}
                      {j.error && <span className="break-all text-danger">{errorText(j.error)}</span>}
                    </div>
                  </div>
                )}

                {j.status === "error" && !active && j.error && (
                  <div className="mt-2 break-all text-[11px] text-danger">{errorText(j.error)}</div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
