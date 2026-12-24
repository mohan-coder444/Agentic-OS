import {
  HiOutlineAdjustmentsHorizontal,
  HiOutlineChatBubbleLeftRight,
  HiOutlinePlay,
  HiOutlineServerStack,
  HiOutlineStar,
  HiOutlineStop,
  HiOutlineTrash,
} from "react-icons/hi2";
import { Badge, Button, EmptyState, Skeleton, cx } from "../ui/primitives";
import { useConfirm } from "../ui/confirm";
import { isActiveModel, modelLabel, removeModelBody } from "../ui/cookbookModels";

export default function RunningTab({
  served,
  loadedMap,
  activeModel,
  serveLoading,
  onStart,
  onStop,
  onConfigure,
  onUseInChat,
  onRemove,
}) {
  const confirm = useConfirm();
  const gb = (b) => (b ? `${(b / 1073741824).toFixed(1)} GB` : "");

  const handleRemove = async (name) => {
    const ok = await confirm({
      title: "Remove this model?",
      body: removeModelBody(name),
      confirmLabel: "Remove",
      tone: "danger",
    });
    if (ok) onRemove(name);
  };

  return (
    <div className="flex flex-col gap-3">
      <p className="max-w-3xl text-[11.5px] leading-relaxed text-subtle">
        Models registered with host Ollama (GPU).{" "}
        <span className="inline-flex items-center gap-1 text-ok">
          <span className="h-1.5 w-1.5 rounded-full bg-ok" aria-hidden="true" />
          loaded
        </span>{" "}
        means resident on the GPU now. The{" "}
        <HiOutlineStar className="inline h-3 w-3 text-brass" aria-hidden="true" /> model answers the{" "}
        <span className="text-muted">Local</span> chat pill and Build-view local picks by default.
      </p>

      {serveLoading ? (
        <div className="flex flex-col gap-2">
          {Array.from({ length: 2 }).map((_, i) => (
            <div key={i} className="rounded-xl border border-line bg-surface p-3">
              <Skeleton className="h-3 w-40" />
              <Skeleton className="mt-2 h-3 w-64" />
              <Skeleton className="mt-3 h-6 w-48" />
            </div>
          ))}
        </div>
      ) : served.length === 0 ? (
        <EmptyState
          icon={HiOutlineServerStack}
          title="Nothing running"
          body="Download a GGUF model in Scan, expand it, and press Run — it will appear here."
        />
      ) : (
        served.map((m) => {
          const loaded = loadedMap[m.name];
          const isDefault = isActiveModel(activeModel, m.name, served);
          return (
            <div key={m.name} className="rounded-xl border border-line bg-surface p-3">
              <div className="flex flex-wrap items-center gap-2.5">
                <span
                  className={cx("h-2 w-2 shrink-0 rounded-full", loaded ? "bg-ok" : "bg-subtle")}
                  title={loaded ? "Loaded on GPU" : "Registered, not loaded"}
                  aria-hidden="true"
                />
                <span className="mono min-w-0 truncate text-[13px] font-medium text-ink" title={modelLabel(m.name)}>
                  {modelLabel(m.name)}
                </span>
                {isDefault && (
                  <Badge tone="brass" className="gap-0.5">
                    <HiOutlineStar className="h-2.5 w-2.5" aria-hidden="true" />
                    default
                  </Badge>
                )}
                <span className="flex-1" />
                <Badge tone={loaded ? "ok" : "neutral"}>{loaded ? "loaded" : "idle"}</Badge>
              </div>

              <div className="mt-1.5 flex flex-wrap items-center gap-x-4 gap-y-1 text-[11px] text-subtle">
                {m.repo_id && (
                  <span className="mono max-w-full truncate sm:max-w-[420px]" title={m.repo_id}>
                    {m.repo_id}
                  </span>
                )}
                {m.size_bytes > 0 && <span className="mono">{gb(m.size_bytes)}</span>}
                {loaded?.context_length > 0 && <span className="mono">ctx {loaded.context_length}</span>}
              </div>

              <div className="mt-3 flex flex-wrap items-center gap-1.5">
                {loaded ? (
                  <Button size="sm" icon={HiOutlineStop} onClick={() => onStop(m.name)}>
                    Stop
                  </Button>
                ) : (
                  <Button size="sm" variant="primary" icon={HiOutlinePlay} onClick={() => onStart(m.name)}>
                    Start
                  </Button>
                )}
                <Button
                  size="sm"
                  variant="ghost"
                  icon={HiOutlineAdjustmentsHorizontal}
                  onClick={() => onConfigure(m.name)}
                >
                  Configure
                </Button>
                {!isDefault && (
                  <Button
                    size="sm"
                    variant="ghost"
                    icon={HiOutlineChatBubbleLeftRight}
                    onClick={() => onUseInChat(m.name)}
                  >
                    Use in Chat
                  </Button>
                )}
                <span className="flex-1" />
                <Button
                  size="sm"
                  variant="danger"
                  icon={HiOutlineTrash}
                  onClick={() => handleRemove(m.name)}
                >
                  Remove
                </Button>
              </div>
            </div>
          );
        })
      )}
    </div>
  );
}
