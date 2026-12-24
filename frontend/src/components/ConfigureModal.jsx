import { HiOutlineClipboardDocument, HiOutlineSparkles } from "react-icons/hi2";
import Modal from "../ui/Modal";
import { Badge, Button, Input, Select, cx } from "../ui/primitives";
import { useToast } from "../ui/toast";
import { isDesktop } from "../ui/desktopBridge";
import { visibleBackends } from "../ui/cookbookModels";

const GROUPS = ["Context & Memory", "GPU & Compute", "Sampling"];

export default function ConfigureModal({
  name,
  schema,
  cfgForm,
  setCfgForm,
  cfgCmd,
  onClose,
  onSave,
  onPreview,
}) {
  const toast = useToast();
  if (!cfgForm) return null;

  const desktop = isDesktop();
  const backends = visibleBackends(
    schema?.backends || [{ id: "ollama", label: "Ollama" }],
    desktop,
    cfgForm.savedBackend ?? cfgForm.backend
  );
  const showPort = !desktop || backends.some((b) => b.id !== "ollama");

  const set = (patch) => setCfgForm({ ...cfgForm, ...patch });
  const applyRecommended = () => {
    const next = { enabled: {}, values: { ...cfgForm.values } };
    for (const f of schema?.flags || []) {
      next.enabled[f.key] = true;
      next.values[f.key] = f.recommended;
    }
    set(next);
  };

  return (
    <Modal
      open
      onClose={onClose}
      title="Run configuration"
      description={name}
      size="lg"
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" onClick={onSave}>
            Save & run with these
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        <div className="flex flex-col gap-1.5">
          <span className="text-[9.5px] uppercase tracking-[0.12em] text-subtle">Backend</span>
          <div className="flex flex-wrap items-center gap-2">
            {backends.map((b) => {
              const active = cfgForm.backend === b.id;
              return (
                <button
                  key={b.id}
                  type="button"
                  onClick={() => {
                    set({ backend: b.id });
                    onPreview("");
                  }}
                  title={b.legacy ? `${b.note || b.label} (saved preview selection)` : b.note || b.label}
                  className={cx(
                    "h-7 rounded-[7px] border px-3 text-[11.5px] font-medium transition-colors",
                    active
                      ? "border-brass-line bg-brass-soft text-brass"
                      : "border-line bg-surface2 text-muted hover:text-ink"
                  )}
                >
                  {b.label}
                  {b.legacy ? " (legacy)" : ""}
                </button>
              );
            })}
            {showPort && (
              <Select
                value={cfgForm.port}
                onChange={(e) => {
                  set({ port: Number(e.target.value) });
                  onPreview("");
                }}
                title="Port preset (used by vLLM / SGLang commands; Ollama serves on 11434)"
                aria-label="Port"
                className="w-[92px]"
              >
                {(schema?.port_presets || [8000]).map((p) => (
                  <option key={p} value={p}>
                    :{p}
                  </option>
                ))}
              </Select>
            )}
          </div>
        </div>

        {cfgForm.backend !== "ollama" ? (
          <div className="flex flex-col gap-2">
            <p className="text-[11.5px] leading-relaxed text-muted">
              One-click Run is Ollama-only. For <span className="mono text-ink">{cfgForm.backend}</span>,
              run this on a CUDA host with the downloaded weights:
            </p>
            <Button size="sm" variant="secondary" className="self-start" onClick={() => onPreview()}>
              Generate command
            </Button>
            {cfgCmd && (
              <div className="relative">
                <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded-lg border border-line bg-code p-3 pr-20 font-mono text-[11px] leading-relaxed text-[#E4E0D8]">
                  {cfgCmd}
                </pre>
                <button
                  type="button"
                  onClick={async () => {
                    await navigator.clipboard?.writeText(cfgCmd);
                    toast.success("Command copied");
                  }}
                  className="absolute right-2 top-2 inline-flex h-6 items-center gap-1 rounded-md border border-[#3A3D44] bg-[#1A1E24] px-2 text-[10.5px] text-[#E4E0D8] transition-colors hover:bg-[#22272F]"
                >
                  <HiOutlineClipboardDocument className="h-3 w-3" aria-hidden="true" />
                  Copy
                </button>
              </div>
            )}
          </div>
        ) : (
          <div className="flex flex-col gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-[9.5px] uppercase tracking-[0.12em] text-subtle">
                Ollama flags
              </span>
              <Button size="xs" variant="accentSoft" icon={HiOutlineSparkles} onClick={applyRecommended}>
                Apply recommended
              </Button>
            </div>

            {GROUPS.map((group) => (
              <div key={group} className="flex flex-col gap-1.5">
                <span className="text-[10.5px] font-medium text-muted">{group}</span>
                {(schema?.flags || [])
                  .filter((f) => f.group === group)
                  .map((f) => {
                    const on = !!cfgForm.enabled[f.key];
                    const isRec = cfgForm.values[f.key] === f.recommended;
                    return (
                      <label
                        key={f.key}
                        className={cx(
                          "flex flex-wrap items-center gap-2 rounded-lg border px-2.5 py-1.5 text-[11.5px] transition-colors",
                          on ? "border-brass-line bg-brass-soft" : "border-line bg-bg"
                        )}
                      >
                        <input
                          type="checkbox"
                          checked={on}
                          onChange={(e) =>
                            setCfgForm({
                              ...cfgForm,
                              enabled: { ...cfgForm.enabled, [f.key]: e.target.checked },
                            })
                          }
                          style={{ accentColor: "var(--accent)" }}
                          className="h-3.5 w-3.5 shrink-0"
                        />
                        <span
                          className="mono w-32 shrink-0 text-[11px] text-ink"
                          title={f.llama_flag ? `llama-server: ${f.llama_flag}` : f.key}
                        >
                          {f.key}
                        </span>
                        {f.type === "bool" ? (
                          <Select
                            value={String(cfgForm.values[f.key] ?? f.default)}
                            onChange={(e) =>
                              setCfgForm({
                                ...cfgForm,
                                values: { ...cfgForm.values, [f.key]: e.target.value === "true" },
                              })
                            }
                            aria-label={`${f.key} value`}
                            className="w-[86px]"
                          >
                            <option value="true">on</option>
                            <option value="false">off</option>
                          </Select>
                        ) : (
                          <Input
                            type="number"
                            value={cfgForm.values[f.key] ?? f.default}
                            onChange={(e) =>
                              setCfgForm({
                                ...cfgForm,
                                values: { ...cfgForm.values, [f.key]: Number(e.target.value) },
                              })
                            }
                            aria-label={`${f.key} value`}
                            className="mono h-7 w-24 text-[11px]"
                          />
                        )}
                        {isRec && on && (
                          <Badge tone="brass">★ rec</Badge>
                        )}
                        <span className="min-w-0 flex-1 truncate text-[10.5px] text-subtle" title={f.desc}>
                          {f.desc}
                        </span>
                      </label>
                    );
                  })}
              </div>
            ))}

            <p className="text-[10.5px] leading-relaxed text-subtle">
              Auto-managed by Ollama, verified on this box:{" "}
              <span className="mono">{(schema?.auto_managed || []).join(" · ")}</span>. Flags apply to
              new chats immediately (context changes reload the model).
            </p>
          </div>
        )}
      </div>
    </Modal>
  );
}
