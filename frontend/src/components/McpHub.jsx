import { useCallback, useEffect, useMemo, useState } from "react";
import {
  HiOutlineArrowPath,
  HiOutlineBolt,
  HiOutlineCheckCircle,
  HiOutlineExclamationTriangle,
  HiOutlinePaperClip,
  HiOutlinePuzzlePiece,
  HiOutlineShieldCheck,
} from "react-icons/hi2";
import api from "../axios";
import { describeAgentError } from "../agentError";
import { Badge, Button, EmptyState, Input, Select, Skeleton, Textarea, cx } from "../ui/primitives";
import { useConfirm } from "../ui/confirm";
import { useToast } from "../ui/toast";

const BASE = "/agent/mcp/servers";

// Fields the form can render. Anything else is edited as raw JSON.
function simpleFields(schema) {
  const props = schema?.properties;
  if (!props || typeof props !== "object") return [];
  const required = new Set(Array.isArray(schema.required) ? schema.required : []);
  const fields = [];
  for (const [name, p] of Object.entries(props)) {
    if (!p || typeof p !== "object") return null;
    const type = Array.isArray(p.type) ? p.type[0] : p.type;
    if (!["string", "number", "integer", "boolean"].includes(type)) return null;
    fields.push({ name, type, required: required.has(name), description: p.description || "", enumValues: Array.isArray(p.enum) ? p.enum : null, maxLength: p.maxLength });
  }
  return fields;
}

function buildArgs(fields, values) {
  const args = {};
  for (const f of fields) {
    const raw = values[f.name];
    if (f.type === "boolean") {
      if (raw === true || raw === false) args[f.name] = raw;
      continue;
    }
    if (raw === undefined || raw === "") continue;
    if (f.type === "number" || f.type === "integer") {
      const n = Number(raw);
      args[f.name] = Number.isFinite(n) ? n : raw;
    } else {
      args[f.name] = raw;
    }
  }
  return args;
}

function ToolForm({ tool, values, setValues, rawJson, setRawJson }) {
  const fields = useMemo(() => simpleFields(tool.inputSchema), [tool]);
  if (fields === null) {
    return (
      <label className="flex flex-col gap-1.5">
        <span className="text-[11.5px] text-muted">Arguments (JSON)</span>
        <Textarea
          rows={6}
          value={rawJson}
          onChange={(e) => setRawJson(e.target.value)}
          className="mono text-[12px]"
          spellCheck={false}
        />
      </label>
    );
  }
  if (!fields.length) return <p className="text-[12px] text-subtle">This tool takes no arguments.</p>;
  return (
    <div className="grid gap-3 sm:grid-cols-2">
      {fields.map((f) => {
        const id = `mcp-arg-${tool.name}-${f.name}`;
        const label = (
          <span className="text-[11.5px] text-muted">
            <span className="mono text-ink">{f.name}</span>
            {f.required && <span className="text-danger"> *</span>}
            {f.description && <span className="block text-[11px] text-subtle">{f.description}</span>}
          </span>
        );
        if (f.type === "boolean") {
          return (
            <label key={f.name} htmlFor={id} className="flex items-start gap-2">
              <input
                id={id}
                type="checkbox"
                checked={values[f.name] === true}
                onChange={(e) => setValues({ ...values, [f.name]: e.target.checked })}
                className="mt-1"
              />
              {label}
            </label>
          );
        }
        return (
          <label key={f.name} htmlFor={id} className={cx("flex flex-col gap-1.5", f.type === "string" && !f.enumValues && "sm:col-span-2")}>
            {label}
            {f.enumValues ? (
              <Select id={id} value={values[f.name] ?? ""} onChange={(e) => setValues({ ...values, [f.name]: e.target.value })}>
                <option value="">Choose…</option>
                {f.enumValues.map((v) => (
                  <option key={String(v)} value={String(v)}>
                    {String(v)}
                  </option>
                ))}
              </Select>
            ) : f.type === "string" && (!f.maxLength || f.maxLength > 200) ? (
              <Textarea
                id={id}
                rows={3}
                value={values[f.name] ?? ""}
                onChange={(e) => setValues({ ...values, [f.name]: e.target.value })}
              />
            ) : (
              <Input
                id={id}
                type={f.type === "string" ? "text" : "number"}
                value={values[f.name] ?? ""}
                onChange={(e) => setValues({ ...values, [f.name]: e.target.value })}
              />
            )}
          </label>
        );
      })}
    </div>
  );
}

export default function McpHub({ onAttach }) {
  const toast = useToast();
  const confirm = useConfirm();
  const [loading, setLoading] = useState(true);
  const [data, setData] = useState({ servers: [], localOnly: false });
  const [busy, setBusy] = useState("");
  const [serverId, setServerId] = useState("");
  const [toolName, setToolName] = useState("");
  const [values, setValues] = useState({});
  const [rawJson, setRawJson] = useState("{}");
  const [review, setReview] = useState(null);
  const [issues, setIssues] = useState([]);
  const [result, setResult] = useState(null);
  const [error, setError] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.get(BASE);
      setData(res.data);
      setError("");
    } catch (e) {
      setError(describeAgentError(e).text);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const server = data.servers.find((s) => s.id === serverId) || null;
  const tool = server?.tools?.find((t) => t.name === toolName) || null;

  const resetCall = () => {
    setReview(null);
    setIssues([]);
    setResult(null);
  };

  const selectTool = (name) => {
    setToolName(name);
    setValues({});
    setRawJson("{}");
    resetCall();
  };

  const connect = async (id) => {
    setBusy(`connect:${id}`);
    try {
      const res = await api.post(`${BASE}/${id}/connect`);
      toast.success("Connected", `${res.data.tools.length} allowed tool${res.data.tools.length === 1 ? "" : "s"}`);
      await load();
      setServerId(id);
      selectTool(res.data.tools[0]?.name || "");
    } catch (e) {
      toast.error("Could not connect", describeAgentError(e).text);
    } finally {
      setBusy("");
    }
  };

  const disconnect = async (id) => {
    setBusy(`disconnect:${id}`);
    try {
      await api.post(`${BASE}/${id}/disconnect`);
      if (serverId === id) {
        setServerId("");
        selectTool("");
      }
      await load();
    } catch (e) {
      toast.error("Could not disconnect", describeAgentError(e).text);
    } finally {
      setBusy("");
    }
  };

  const currentArgs = () => {
    const fields = simpleFields(tool.inputSchema);
    if (fields !== null) return buildArgs(fields, values);
    try {
      const parsed = JSON.parse(rawJson || "{}");
      return parsed;
    } catch {
      return undefined;
    }
  };

  const doReview = async () => {
    resetCall();
    const args = currentArgs();
    if (!args || typeof args !== "object" || Array.isArray(args)) {
      setIssues([{ path: "arguments", message: "Arguments must be a JSON object" }]);
      return;
    }
    setBusy("review");
    // Captured now: the approval and its result belong to this server even if
    // the user switches or disconnects while a request or dialog is open.
    const target = { id: server.id, label: server.label };
    try {
      const res = await api.post(`${BASE}/${target.id}/review`, { tool: tool.name, arguments: args });
      setReview({ ...res.data, serverId: target.id, serverLabel: target.label });
    } catch (e) {
      const d = e?.response?.data;
      if (Array.isArray(d?.issues)) setIssues(d.issues);
      else toast.error("Review failed", describeAgentError(e).text);
    } finally {
      setBusy("");
    }
  };

  const run = async () => {
    if (!review) return;
    const approved = review;
    const ok = await confirm({
      title: `Run ${approved.tool}?`,
      description: approved.serverLabel,
      body: approved.readOnlyHint
        ? "Nexus will send the reviewed arguments once. The server says this tool only reads data."
        : "Nexus will send the reviewed arguments once. This tool may change data on the server, and Nexus will not retry it.",
      confirmLabel: "Run tool",
      tone: approved.readOnlyHint ? undefined : "danger",
    });
    if (!ok) return;
    setBusy("call");
    setReview(null);
    try {
      const res = await api.post(`${BASE}/${approved.serverId}/call`, {
        tool: approved.tool,
        arguments: approved.arguments,
        reviewId: approved.reviewId,
        confirm: true,
      });
      setResult({ ...res.data, serverId: approved.serverId, serverLabel: approved.serverLabel });
    } catch (e) {
      const described = describeAgentError(e);
      setResult({ failed: true, text: described.text, tool: approved.tool, serverId: approved.serverId, serverLabel: approved.serverLabel });
      if (e?.response?.status === 403) await load();
    } finally {
      setBusy("");
    }
  };

  const attach = () => {
    if (!result || result.failed || !onAttach) return;
    // The server builds the attachment inside the workspace's bounds (label
    // ≤ 100, text ≤ 8000, truncation marked within that), so nothing here can
    // push it over and have the workspace cut the marker off.
    const a = result.attachment;
    if (!a || typeof a.label !== "string" || typeof a.text !== "string") {
      toast.error("Could not attach", "This result has no attachable text.");
      return;
    }
    const accepted = onAttach(a.label, a.text);
    if (accepted === false) {
      toast.error("Could not attach", "The workspace refused this result.");
      return;
    }
    toast.success("Attached", a.label);
  };

  if (loading && !data.servers.length) {
    return (
      <div className="flex flex-col gap-2 p-4" aria-busy="true">
        <Skeleton className="h-4 w-40" />
        <Skeleton className="h-16 w-full" />
      </div>
    );
  }

  return (
    <section aria-label="MCP tools" className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <HiOutlinePuzzlePiece className="h-4 w-4 text-brass" aria-hidden="true" />
        <h1 className="text-[14px] font-medium text-ink">MCP tools</h1>
        <span className="flex-1" />
        <Button size="sm" variant="ghost" icon={HiOutlineArrowPath} onClick={load} disabled={loading}>
          Refresh
        </Button>
      </div>

      {error && (
        <p role="alert" className="text-[12.5px] text-danger">
          {error}
        </p>
      )}

      {data.localOnly && (
        <p role="status" className="flex items-center gap-2 rounded-lg border border-line bg-surface2 px-3 py-2 text-[12.5px] text-muted">
          <HiOutlineShieldCheck className="h-4 w-4" aria-hidden="true" />
          Local-only mode is on, so MCP tools are turned off.
        </p>
      )}

      {!data.servers.length && !error ? (
        <EmptyState
          icon={HiOutlinePuzzlePiece}
          title="No MCP servers"
          body="An operator adds servers with NEXUS_MCP_SERVERS on the agent service. See backend/services/agent/mcp/README.md."
        />
      ) : (
        <ul className="flex flex-col gap-2">
          {data.servers.map((s) => (
            <li key={s.id} className={cx("rounded-xl border bg-surface p-3", serverId === s.id ? "border-brass-line" : "border-line")}>
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-[13px] font-medium text-ink">{s.label}</span>
                <span className="mono text-[11px] text-subtle">{s.host}</span>
                <Badge tone={s.connected ? "ok" : "neutral"}>{s.connected ? "connected" : "not connected"}</Badge>
                {s.connected && s.protocol === "legacy" && <Badge tone="warn">legacy protocol</Badge>}
                <span className="flex-1" />
                {s.connected ? (
                  <>
                    <Button size="sm" variant={serverId === s.id ? "accentSoft" : "secondary"} onClick={() => { setServerId(s.id); selectTool(s.tools?.[0]?.name || ""); }}>
                      Use
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => disconnect(s.id)} disabled={!!busy}>
                      Disconnect
                    </Button>
                  </>
                ) : (
                  <Button size="sm" variant="primary" onClick={() => connect(s.id)} disabled={!!busy || data.localOnly}>
                    {busy === `connect:${s.id}` ? "Connecting…" : "Connect"}
                  </Button>
                )}
              </div>
              <p className="mt-1 text-[11px] text-subtle">
                Allowed: <span className="mono">{s.allowedTools.join(", ")}</span>
                {s.connected && s.missingTools?.length > 0 && <> · not offered by server: <span className="mono">{s.missingTools.join(", ")}</span></>}
              </p>
            </li>
          ))}
        </ul>
      )}

      {server?.connected && (
        <div className="flex flex-col gap-3 rounded-xl border border-line bg-surface p-3">
          {!server.tools?.length ? (
            <p className="text-[12.5px] text-muted">This server offers none of the allowed tools.</p>
          ) : (
            <>
              <label className="flex flex-col gap-1.5" htmlFor="mcp-tool">
                <span className="text-[11.5px] text-muted">Tool</span>
                <Select id="mcp-tool" value={toolName} onChange={(e) => selectTool(e.target.value)}>
                  {server.tools.map((t) => (
                    <option key={t.name} value={t.name}>
                      {t.title || t.name}
                    </option>
                  ))}
                </Select>
              </label>
              {tool && (
                <>
                  <div className="flex flex-wrap items-center gap-2">
                    {tool.description && <p className="text-[12px] leading-relaxed text-muted">{tool.description}</p>}
                    <Badge tone={tool.readOnlyHint ? "neutral" : "warn"}>{tool.readOnlyHint ? "reads (server claim)" : "may write"}</Badge>
                  </div>
                  <ToolForm tool={tool} values={values} setValues={(v) => { setValues(v); resetCall(); }} rawJson={rawJson} setRawJson={(v) => { setRawJson(v); resetCall(); }} />
                  {issues.length > 0 && (
                    <ul role="alert" className="flex flex-col gap-0.5 text-[12px] text-danger">
                      {issues.map((i, n) => (
                        <li key={n}>
                          <span className="mono">{i.path || "arguments"}</span>: {i.message}
                        </li>
                      ))}
                    </ul>
                  )}
                  <div className="flex flex-wrap gap-2">
                    <Button size="sm" variant="secondary" icon={HiOutlineShieldCheck} onClick={doReview} disabled={!!busy || data.localOnly}>
                      {busy === "review" ? "Checking…" : "Review arguments"}
                    </Button>
                  </div>
                </>
              )}

              {review && review.serverId === serverId && (
                <div className="flex flex-col gap-2 rounded-lg border border-brass-line bg-brass-soft/40 p-3" aria-live="polite">
                  <span className="text-[11.5px] font-medium text-ink">These exact arguments will be sent to {review.tool}:</span>
                  <pre className="mono max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-md bg-surface2 p-2 text-[11.5px] text-ink">
                    {JSON.stringify(review.arguments, null, 2)}
                  </pre>
                  <div className="flex flex-wrap gap-2">
                    <Button size="sm" variant="primary" icon={HiOutlineBolt} onClick={run} disabled={!!busy}>
                      {busy === "call" ? "Running…" : "Approve and run"}
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => setReview(null)} disabled={!!busy}>
                      Cancel
                    </Button>
                  </div>
                </div>
              )}

              {result && result.serverId === serverId && (
                <div className="flex flex-col gap-2" aria-live="polite">
                  <div className="flex flex-wrap items-center gap-2">
                    {result.failed || result.isError ? (
                      <HiOutlineExclamationTriangle className="h-4 w-4 text-danger" aria-hidden="true" />
                    ) : (
                      <HiOutlineCheckCircle className="h-4 w-4 text-ok" aria-hidden="true" />
                    )}
                    <span className="text-[12.5px] font-medium text-ink">
                      {result.failed ? "Call failed" : result.isError ? "Tool reported an error" : "Result"}
                    </span>
                    {!result.failed && <Badge tone="warn">untrusted output</Badge>}
                    {result.truncated && <Badge>truncated</Badge>}
                    {!result.failed && typeof result.elapsedMs === "number" && (
                      <span className="text-[11px] text-subtle">{result.elapsedMs} ms</span>
                    )}
                    <span className="flex-1" />
                    {!result.failed && onAttach && (
                      <Button size="sm" variant="accentSoft" icon={HiOutlinePaperClip} onClick={attach}>
                        Attach to prompt
                      </Button>
                    )}
                  </div>
                  <pre
                    className={cx(
                      "mono max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-md border p-2 text-[11.5px]",
                      result.failed ? "border-[color:var(--danger-line)] text-danger" : "border-line bg-surface2 text-ink"
                    )}
                  >
                    {result.text || "(empty result)"}
                  </pre>
                </div>
              )}
            </>
          )}
        </div>
      )}
    </section>
  );
}
