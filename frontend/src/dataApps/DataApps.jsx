import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  HiOutlineArrowDownTray,
  HiOutlineArrowPath,
  HiOutlineCheckCircle,
  HiOutlineCpuChip,
  HiOutlinePlus,
  HiOutlineStop,
  HiOutlineTrash,
  HiOutlineXCircle,
} from "react-icons/hi2";
import api from "../axios";
import { Badge, Button, IconButton, Input, Segmented, Select, Skeleton, Textarea, cx } from "../ui/primitives";
import LiveApp from "./LiveApp";
import {
  FIELD_TYPES,
  LIMITS,
  blankDefinition,
  buildZip,
  checkAdditiveEdit,
  definitionFromDraft,
  describeProjectError,
  newRowKey,
  normalizeChecks,
  reconcileWithSaved,
  rowsFromDefinition,
  safeFileName,
  sameDefinition,
  selectionAfterOpen,
} from "./model";

const BASE = "/agent/projects";

const WORK_TABS = [
  { value: "definition", label: "Definition" },
  { value: "files", label: "Files" },
  { value: "history", label: "History" },
];

const PANES = [
  { value: "work", label: "Workbench" },
  { value: "live", label: "Live app" },
];

// Any draft placed in the editor is first made compatible with the saved
// definition, so saved fields stay locked and Save is never blocked by
// something the editor cannot undo.
function draftFrom(definition, saved) {
  const merged = reconcileWithSaved(definition, saved);
  return {
    title: merged.title,
    rows: rowsFromDefinition(merged, saved),
    filterField: merged.filterField || "",
  };
}

function downloadBlob(name, blob) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function slug(text) {
  return (
    String(text || "project")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 40) || "project"
  );
}

function Checks({ checks, label = "Checks" }) {
  if (!checks?.length) return null;
  return (
    <ul className="flex flex-wrap gap-1" aria-label={label}>
      {checks.map((check) => (
        <li
          key={check.name}
          data-check={check.name}
          data-ok={check.ok ? "true" : "false"}
          className={cx(
            "inline-flex items-center gap-1 rounded-[5px] border px-1.5 py-0.5",
            check.ok
              ? "border-[color:var(--success-line)] text-ok"
              : "border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] text-danger"
          )}
        >
          {check.ok ? (
            <HiOutlineCheckCircle className="h-3 w-3" aria-hidden="true" />
          ) : (
            <HiOutlineXCircle className="h-3 w-3" aria-hidden="true" />
          )}
          <span className="mono text-[10px]">{check.name}</span>
          <span className="sr-only">{check.ok ? "passed" : "failed"}</span>
        </li>
      ))}
    </ul>
  );
}

/**
 * DataApps — the Build area's data-app workbench.
 *
 * The left pane edits a draft definition (by local-model generation or by
 * hand); the right pane always shows the last saved revision running in the
 * trusted runtime against the live record API. A draft is never discarded on a
 * failed generate or save, and a response only lands if the request that
 * started it is still current for the selected project.
 */
export default function DataApps({ workspaceContext, contextBar }) {
  const [list, setList] = useState([]);
  const [listLoading, setListLoading] = useState(true);
  const [listError, setListError] = useState("");
  const [project, setProject] = useState(null);
  const [selectedId, setSelectedId] = useState("");
  const [opening, setOpening] = useState(false);
  const [draft, setDraft] = useState(() => draftFrom(blankDefinition(), null));
  const [prompt, setPrompt] = useState("");
  const [generating, setGenerating] = useState(false);
  const [modelUsed, setModelUsed] = useState("");
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState(null); // {tone, message, checks?, stale?}
  const [tab, setTab] = useState("definition");
  const [pane, setPane] = useState("work");
  const [fileIdx, setFileIdx] = useState(0);
  const [viewRevision, setViewRevision] = useState(null);
  const [generated, setGenerated] = useState(null); // {definition, modelUsed} held back because the user kept editing
  const seqRef = useRef(0);
  const generateRef = useRef(null);
  const projectRef = useRef(null);
  const definitionRef = useRef(null);

  const saved = project?.definition || null;
  const definition = useMemo(() => definitionFromDraft(draft), [draft]);
  projectRef.current = project;
  definitionRef.current = definition;
  const problems = useMemo(() => {
    const out = checkAdditiveEdit(saved, definition);
    if (!definition.title) out.push("Give the app a title.");
    if (definition.fields.length === 0) out.push("Add at least one field.");
    if (definition.fields.length > LIMITS.fields) out.push(`Use at most ${LIMITS.fields} fields.`);
    definition.fields.forEach((field, i) => {
      if (!field.label) out.push(`Field ${i + 1} needs a label.`);
      if (field.type === "choice" && field.options.length === 0)
        out.push(`"${field.label || `Field ${i + 1}`}" needs at least one choice.`);
    });
    return out;
  }, [definition, saved]);
  const dirty = useMemo(
    () => !saved || JSON.stringify(saved) !== JSON.stringify(definition),
    [definition, saved]
  );

  const loadList = useCallback(async () => {
    setListLoading(true);
    setListError("");
    try {
      const res = await api.get(BASE);
      setList(Array.isArray(res.data?.projects) ? res.data.projects : []);
    } catch (error) {
      setListError(describeProjectError(error).message);
    } finally {
      setListLoading(false);
    }
  }, []);

  useEffect(() => {
    loadList();
  }, [loadList]);

  useEffect(
    () => () => {
      seqRef.current += 1;
      generateRef.current?.abort();
    },
    []
  );

  const cancelGenerate = useCallback(() => {
    generateRef.current?.abort();
    generateRef.current = null;
    setGenerating(false);
  }, []);

  const startNew = useCallback(() => {
    seqRef.current += 1;
    cancelGenerate();
    setProject(null);
    setSelectedId("");
    setDraft(draftFrom(blankDefinition(), null));
    setNotice(null);
    setModelUsed("");
    setGenerated(null);
    setViewRevision(null);
    setTab("definition");
    setPane("work");
  }, [cancelGenerate]);

  const openProject = useCallback(
    async (id, { keepDraft = false } = {}) => {
      if (!id) return startNew();
      const seq = ++seqRef.current;
      cancelGenerate();
      setSelectedId(id);
      setOpening(true);
      if (!keepDraft) setNotice(null);
      try {
        const res = await api.get(`${BASE}/${encodeURIComponent(id)}`);
        if (seq !== seqRef.current) return;
        const next = res.data?.project;
        if (!next?.definition) throw new Error("bad project");
        setProject(next);
        setGenerated(null);
        if (!keepDraft) {
          setDraft(draftFrom(next.definition, next.definition));
          setModelUsed("");
        } else {
          // Keep the user's edits, merged onto the latest saved fields and choices.
          setDraft((prev) => draftFrom(definitionFromDraft(prev), next.definition));
          setNotice({
            tone: "neutral",
            message: `Loaded revision ${next.revision} and kept your edits. Review them, then save.`,
          });
        }
        setFileIdx(0);
        setViewRevision(null);
      } catch (error) {
        if (seq !== seqRef.current) return;
        setSelectedId(selectionAfterOpen({ requestedId: id, ok: false, current: projectRef.current }));
        const info = describeProjectError(error);
        setNotice({ tone: "danger", message: info.message === "The request was not accepted." ? "This project could not be opened." : info.message });
      } finally {
        if (seq === seqRef.current) setOpening(false);
      }
    },
    [cancelGenerate, startNew]
  );

  const generate = useCallback(async () => {
    const request = prompt.trim();
    if (!request || generating) return;
    generateRef.current?.abort();
    const controller = new AbortController();
    generateRef.current = controller;
    const seq = seqRef.current;
    const sent = definition;
    setGenerating(true);
    setNotice(null);
    setGenerated(null);
    try {
      const body = { prompt: request };
      if (project) body.definition = sent;
      if (workspaceContext) body.workspaceContext = workspaceContext;
      const res = await api.post("/agent/generate-project", body, { signal: controller.signal });
      if (seq !== seqRef.current || generateRef.current !== controller) return;
      const next = res.data?.definition;
      if (!next || !Array.isArray(next.fields)) {
        setNotice({ tone: "danger", message: res.data?.message || "The model did not return a definition. Your draft is unchanged." });
        return;
      }
      const model = typeof res.data.modelUsed === "string" ? res.data.modelUsed : "";
      if (!sameDefinition(definitionRef.current, sent)) {
        // The user edited while the model ran; hold the result instead of overwriting.
        setGenerated({ definition: next, modelUsed: model });
        setNotice({
          tone: "neutral",
          message: "The model finished, but you changed the draft meanwhile. Your edits are kept.",
        });
        return;
      }
      setDraft(draftFrom(next, saved));
      setModelUsed(model);
      setNotice({ tone: "neutral", message: "Draft updated from the model. Review it, then save to run checks." });
      setTab("definition");
    } catch (error) {
      if (seq !== seqRef.current || generateRef.current !== controller) return;
      const info = describeProjectError(error);
      if (info.cancelled) setNotice({ tone: "neutral", message: "Generation cancelled. Your draft is unchanged." });
      else setNotice({ tone: "danger", message: `${info.message} Your draft is unchanged.`, checks: info.checks });
    } finally {
      if (generateRef.current === controller) {
        generateRef.current = null;
        setGenerating(false);
      }
    }
  }, [definition, generating, project, prompt, saved, workspaceContext]);

  const save = useCallback(async () => {
    if (saving || problems.length || !dirty) return;
    const seq = seqRef.current;
    setSaving(true);
    setNotice(null);
    try {
      const res = project
        ? await api.put(`${BASE}/${encodeURIComponent(project.id)}`, { definition, revision: project.revision })
        : await api.post(BASE, { definition });
      if (seq !== seqRef.current) return;
      const next = res.data?.project;
      if (!next?.definition) throw new Error("bad project");
      setProject(next);
      setSelectedId(next.id);
      setDraft(draftFrom(next.definition, next.definition));
      setNotice({ tone: "ok", message: `Saved revision ${next.revision}.`, checks: normalizeChecks(next.checks) });
      setPane("live");
      loadList();
    } catch (error) {
      if (seq !== seqRef.current) return;
      const info = describeProjectError(error);
      setNotice({
        tone: "danger",
        message: project
          ? `${info.message} Revision ${project.revision} is still the running version.`
          : info.message,
        checks: info.checks,
        stale: info.stale,
      });
    } finally {
      if (seq === seqRef.current) setSaving(false);
    }
  }, [definition, dirty, loadList, problems.length, project, saving]);

  const updateRow = (key, patch) =>
    setDraft((prev) => ({ ...prev, rows: prev.rows.map((row) => (row.key === key ? { ...row, ...patch } : row)) }));
  const removeRow = (key) =>
    setDraft((prev) => ({ ...prev, rows: prev.rows.filter((row) => row.key !== key || row.saved) }));
  const addRow = () =>
    setDraft((prev) =>
      prev.rows.length >= LIMITS.fields
        ? prev
        : {
            ...prev,
            rows: [...prev.rows, { key: newRowKey(), id: null, label: "", type: "text", optionsText: "", saved: false }],
          }
    );

  const files = Array.isArray(project?.files) ? project.files.filter((file) => safeFileName(file?.name)) : [];
  const activeFile = files[Math.min(fileIdx, Math.max(files.length - 1, 0))];
  const projectChecks = normalizeChecks(project?.checks);
  const allChecksOk = projectChecks.length > 0 && projectChecks.every((check) => check.ok);
  const history = Array.isArray(project?.history) ? [...project.history].reverse() : [];
  const busy = saving || generating || opening;

  const downloadAll = () => {
    if (!files.length) return;
    downloadBlob(`${slug(project.title)}-r${project.revision}.zip`, new Blob([buildZip(files)], { type: "application/zip" }));
  };

  return (
    <section aria-label="Data apps" data-testid="data-apps" className="flex h-full min-h-0 flex-col bg-bg">
      <h1 className="sr-only">Data apps</h1>
      {/* project bar */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-2 sm:px-4">
        <label htmlFor="data-app-project" className="sr-only">
          Project
        </label>
        <Select
          id="data-app-project"
          className="w-48 sm:w-60"
          value={selectedId}
          disabled={busy}
          onChange={(event) => openProject(event.target.value)}
        >
          <option value="">{listLoading ? "Loading projects…" : "New data app (unsaved)"}</option>
          {list.map((item) => (
            <option key={item.id} value={item.id}>
              {/* Two projects can share a title; the short id keeps the options distinguishable. */}
              {item.title} · r{item.revision}
              {list.some((other) => other.id !== item.id && other.title === item.title) ? ` · ${item.id.slice(-4)}` : ""}
            </option>
          ))}
        </Select>
        <IconButton label="Reload project list" size="sm" onClick={loadList} disabled={listLoading}>
          <HiOutlineArrowPath className={cx("h-3.5 w-3.5", listLoading && "motion-safe:animate-spin")} />
        </IconButton>
        <Button size="sm" variant="ghost" icon={HiOutlinePlus} onClick={startNew} disabled={busy}>
          New
        </Button>
        {listError && (
          <span role="alert" className="text-[11px] text-danger">
            {listError}
          </span>
        )}
        <span className="flex-1" />
        <Segmented label="Pane" options={PANES} value={pane} onChange={setPane} className="lg:hidden" />
      </div>

      <div className="flex min-h-0 flex-1 flex-col lg:flex-row">
        {/* workbench */}
        <div
          className={cx(
            "min-h-0 flex-1 flex-col border-line lg:flex lg:max-w-[34rem] lg:border-r",
            pane === "work" ? "flex" : "hidden"
          )}
        >
          <form
            className="shrink-0 border-b border-line px-3 py-3 sm:px-4"
            onSubmit={(event) => {
              event.preventDefault();
              generate();
            }}
          >
            <label htmlFor="data-app-prompt" className="micro text-[9.5px]">
              {project ? "Describe a change" : "Describe the app"}
            </label>
            <Textarea
              id="data-app-prompt"
              className="mt-1.5"
              rows={2}
              maxLength={LIMITS.prompt}
              value={prompt}
              onChange={(event) => setPrompt(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
                  event.preventDefault();
                  generate();
                }
              }}
              placeholder={
                project
                  ? "e.g. add an optional due date and a Blocked status"
                  : "e.g. track job applications with company, salary and status"
              }
            />
            {contextBar && <div className="mt-2 min-w-0">{contextBar}</div>}
            <div className="mt-2 flex flex-wrap items-center gap-2">
              <span className="min-w-0 flex-1 text-[10.5px] leading-snug text-subtle">
                A local model drafts the definition. Nothing runs until you save and the checks pass.
              </span>
              {generating ? (
                <Button size="sm" variant="secondary" icon={HiOutlineStop} onClick={cancelGenerate}>
                  Cancel
                </Button>
              ) : (
                <Button
                  type="submit"
                  size="sm"
                  variant="accentSoft"
                  icon={HiOutlineCpuChip}
                  disabled={!prompt.trim() || saving || opening}
                >
                  Generate draft
                </Button>
              )}
            </div>
            {generating && (
              <p className="mt-1.5 text-[11px] text-muted" role="status">
                Waiting for the local model…
              </p>
            )}
          </form>

          <div className="flex shrink-0 items-center gap-2 px-3 pt-2 sm:px-4">
            <Segmented label="Workbench section" options={WORK_TABS} value={tab} onChange={setTab} />
          </div>

          <div className="scroll-none min-h-0 flex-1 overflow-y-auto px-3 py-3 sm:px-4">
            {tab === "definition" && (
              <div className="flex flex-col gap-3">
                <div className="flex flex-col gap-1">
                  <label htmlFor="data-app-title" className="text-[11.5px] font-medium text-muted">
                    Title
                  </label>
                  <Input
                    id="data-app-title"
                    maxLength={LIMITS.text}
                    value={draft.title}
                    onChange={(event) => setDraft((prev) => ({ ...prev, title: event.target.value }))}
                  />
                </div>

                <fieldset className="flex flex-col gap-2">
                  <legend className="mb-1 flex w-full items-center gap-2 text-[11.5px] font-medium text-muted">
                    Fields
                    <span className="text-[10.5px] font-normal text-subtle">
                      {draft.rows.length}/{LIMITS.fields}
                    </span>
                  </legend>
                  {draft.rows.map((row, i) => (
                    <div key={row.key} className="rounded-lg border border-line bg-surface p-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <Input
                          aria-label={`Field ${i + 1} label`}
                          className="min-w-0 flex-1"
                          maxLength={LIMITS.text}
                          value={row.label}
                          placeholder="Label"
                          onChange={(event) => updateRow(row.key, { label: event.target.value })}
                        />
                        <Select
                          aria-label={`Field ${i + 1} type`}
                          className="w-28"
                          value={row.type}
                          disabled={row.saved}
                          onChange={(event) => updateRow(row.key, { type: event.target.value })}
                        >
                          {FIELD_TYPES.map((type) => (
                            <option key={type} value={type}>
                              {type}
                            </option>
                          ))}
                        </Select>
                        {row.saved ? (
                          <span className="mono text-[10px] text-subtle" title="Saved fields keep their id and type">
                            {row.id}
                          </span>
                        ) : (
                          <IconButton
                            label={`Remove field ${row.label || i + 1}`}
                            size="sm"
                            tone="danger"
                            onClick={() => removeRow(row.key)}
                          >
                            <HiOutlineTrash className="h-3.5 w-3.5" />
                          </IconButton>
                        )}
                      </div>
                      {row.type === "choice" && (
                        <Input
                          aria-label={`Field ${i + 1} choices, comma separated`}
                          className="mt-2"
                          value={row.optionsText}
                          placeholder="Choices, comma separated"
                          onChange={(event) => updateRow(row.key, { optionsText: event.target.value })}
                        />
                      )}
                    </div>
                  ))}
                  <Button
                    size="sm"
                    variant="ghost"
                    icon={HiOutlinePlus}
                    className="self-start"
                    onClick={addRow}
                    disabled={draft.rows.length >= LIMITS.fields}
                  >
                    Add field
                  </Button>
                </fieldset>

                <div className="flex flex-col gap-1">
                  <label htmlFor="data-app-filter" className="text-[11.5px] font-medium text-muted">
                    Default filter
                  </label>
                  <Select
                    id="data-app-filter"
                    value={definition.filterField || ""}
                    onChange={(event) => setDraft((prev) => ({ ...prev, filterField: event.target.value }))}
                  >
                    <option value="">None</option>
                    {definition.fields.map((field) => (
                      <option key={field.id} value={field.id}>
                        {field.label || field.id}
                      </option>
                    ))}
                  </Select>
                </div>

                {problems.length > 0 && (
                  <ul className="list-disc space-y-0.5 pl-4 text-[11.5px] text-warn" aria-label="Problems with this draft">
                    {problems.map((problem) => (
                      <li key={problem}>{problem}</li>
                    ))}
                  </ul>
                )}

                <details className="rounded-lg border border-line bg-surface">
                  <summary className="cursor-pointer px-3 py-1.5 text-[11.5px] text-muted">Definition JSON</summary>
                  <pre className="mono max-h-56 overflow-auto px-3 pb-2 text-[10.5px] text-ink">
                    {JSON.stringify(definition, null, 2)}
                  </pre>
                </details>
              </div>
            )}

            {tab === "files" &&
              (!project ? (
                <p className="text-[12px] text-subtle">Save the app to produce its files.</p>
              ) : files.length === 0 ? (
                <p className="text-[12px] text-subtle">This revision has no files.</p>
              ) : (
                <div className="flex flex-col gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <Select
                      aria-label="File"
                      className="min-w-0 flex-1"
                      value={String(fileIdx)}
                      onChange={(event) => setFileIdx(Number(event.target.value))}
                    >
                      {files.map((file, i) => (
                        <option key={file.name} value={String(i)}>
                          {file.name}
                        </option>
                      ))}
                    </Select>
                    <Button
                      size="sm"
                      variant="ghost"
                      icon={HiOutlineArrowDownTray}
                      onClick={() =>
                        downloadBlob(
                          activeFile.name.split("/").pop(),
                          new Blob([activeFile.content], { type: "text/plain" })
                        )
                      }
                    >
                      File
                    </Button>
                    <Button size="sm" variant="secondary" icon={HiOutlineArrowDownTray} onClick={downloadAll}>
                      Project .zip
                    </Button>
                  </div>
                  <pre
                    className="mono max-h-[60vh] overflow-auto rounded-lg border border-line bg-surface p-3 text-[11px] leading-relaxed text-ink"
                    aria-label={`Contents of ${activeFile.name}`}
                    tabIndex={0}
                  >
                    {activeFile.content}
                  </pre>
                  <p className="text-[10.5px] text-subtle">
                    Run the download with <code className="mono">node server.js</code>. It listens on loopback only.
                  </p>
                </div>
              ))}

            {tab === "history" &&
              (!project ? (
                <p className="text-[12px] text-subtle">No saved revisions yet.</p>
              ) : (
                <ol className="flex flex-col gap-1.5">
                  {history.map((entry) => {
                    const open = viewRevision === entry.revision;
                    return (
                      <li key={entry.revision} className="rounded-lg border border-line bg-surface">
                        <button
                          type="button"
                          aria-expanded={open}
                          onClick={() => setViewRevision(open ? null : entry.revision)}
                          className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[12px] text-ink"
                        >
                          <span className="mono text-[11px]">r{entry.revision}</span>
                          <span className="min-w-0 flex-1 truncate text-muted">
                            {entry.definition?.title} · {entry.definition?.fields?.length || 0} fields
                          </span>
                          {entry.revision === project.revision && <Badge tone="brass">running</Badge>}
                        </button>
                        {open && (
                          <ul className="border-t border-line px-3 py-1.5 text-[11.5px] text-muted">
                            {(entry.definition?.fields || []).map((field) => (
                              <li key={field.id}>
                                {field.label} <span className="mono text-[10px] text-subtle">{field.type}</span>
                                {field.options?.length ? ` · ${field.options.join(", ")}` : ""}
                              </li>
                            ))}
                          </ul>
                        )}
                      </li>
                    );
                  })}
                </ol>
              ))}
          </div>

          <div className="shrink-0 border-t border-line px-3 py-2 sm:px-4">
            {notice && (
              <div
                role={notice.tone === "danger" ? "alert" : "status"}
                className={cx(
                  "mb-2 flex flex-col gap-1.5 text-[11.5px]",
                  notice.tone === "danger" ? "text-danger" : notice.tone === "ok" ? "text-ok" : "text-muted"
                )}
              >
                <span>{notice.message}</span>
                <Checks checks={notice.checks} label="Save checks" />
                {generated && (
                  <span className="flex flex-wrap gap-2">
                    <Button
                      size="xs"
                      variant="secondary"
                      onClick={() => {
                        setDraft(draftFrom(generated.definition, saved));
                        setModelUsed(generated.modelUsed);
                        setGenerated(null);
                        setNotice({ tone: "neutral", message: "Model draft applied. Review it, then save." });
                        setTab("definition");
                      }}
                    >
                      Replace my edits with the model draft
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => {
                        setGenerated(null);
                        setNotice(null);
                      }}
                    >
                      Keep my edits
                    </Button>
                  </span>
                )}
                {notice.stale && project && (
                  <Button
                    size="xs"
                    variant="secondary"
                    className="self-start"
                    onClick={() => openProject(project.id, { keepDraft: true })}
                  >
                    Load latest revision, keep my edits
                  </Button>
                )}
              </div>
            )}
            <div className="flex flex-wrap items-center gap-2">
              <span className="min-w-0 flex-1 truncate text-[10.5px] text-subtle">
                {modelUsed ? `Drafted by ${modelUsed}` : dirty ? "Unsaved draft" : "Draft matches the saved revision"}
              </span>
              {project && dirty && (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => {
                    setDraft(draftFrom(project.definition, project.definition));
                    setModelUsed("");
                  }}
                >
                  Discard draft
                </Button>
              )}
              <Button
                size="sm"
                variant="primary"
                onClick={save}
                disabled={busy || problems.length > 0 || !dirty}
                data-testid="data-app-save"
              >
                {saving ? "Running checks…" : project ? `Save as r${project.revision + 1}` : "Create app"}
              </Button>
            </div>
          </div>
        </div>

        {/* live app */}
        <div className={cx("min-h-0 flex-1 flex-col lg:flex", pane === "live" ? "flex" : "hidden")}>
          <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-2 sm:px-4">
            <span className="min-w-0 truncate text-[13px] font-semibold text-ink">
              {project ? project.title : "Live app"}
            </span>
            {project && (
              <>
                <Badge tone="brass">r{project.revision}</Badge>
                <Badge tone={allChecksOk ? "ok" : "danger"}>
                  {allChecksOk ? "checks passed" : "checks incomplete"}
                </Badge>
              </>
            )}
            <span className="flex-1" />
            {project && files.length > 0 && (
              <Button size="xs" variant="ghost" icon={HiOutlineArrowDownTray} onClick={downloadAll}>
                Download
              </Button>
            )}
          </div>
          {project && projectChecks.length > 0 && (
            <div className="shrink-0 border-b border-line px-3 py-1.5 sm:px-4">
              <Checks checks={projectChecks} label={`Checks for revision ${project.revision}`} />
            </div>
          )}
          <div className="scroll-none min-h-0 flex-1 overflow-y-auto px-3 py-3 sm:px-4">
            {opening && !project ? (
              <div className="space-y-2">
                <Skeleton className="h-8 w-full" />
                <Skeleton className="h-24 w-full" />
              </div>
            ) : project ? (
              <LiveApp key={`${project.id}:${project.revision}`} project={project} />
            ) : (
              <div className="flex h-full flex-col items-start justify-center gap-2 px-1 text-[12.5px] text-muted">
                <p className="text-ink">Nothing is running yet.</p>
                <p className="max-w-sm leading-relaxed">
                  Generate or write a definition, then create the app. Once its checks pass, the form, records and
                  filter appear here and use your saved data.
                </p>
              </div>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
