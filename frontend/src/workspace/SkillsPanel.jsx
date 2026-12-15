import { useId, useRef, useState } from "react";
import {
  HiOutlineArrowUpTray,
  HiOutlineChevronDown,
  HiOutlineExclamationTriangle,
  HiOutlineMagnifyingGlass,
  HiOutlineTrash,
} from "react-icons/hi2";
import { Badge, Button, IconButton, Input, Segmented, cx } from "../ui/primitives";
import { LIMITS, classifyImportFiles, parseSkillFile, searchSkills } from "./skills.js";
import { useWorkspaceInternal } from "./WorkspaceProvider.jsx";

const FILTERS = [
  { value: "all", label: "All" },
  { value: "on", label: "On" },
  { value: "imported", label: "Imported" },
];

function Switch({ checked, onChange, label }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      title={label}
      onClick={() => onChange(!checked)}
      className="relative inline-flex min-h-6 shrink-0 items-center justify-center py-0.5"
    >
      <span
        aria-hidden="true"
        className={cx(
          "inline-flex h-5 w-9 items-center rounded-full border transition-colors duration-150",
          checked ? "border-brass-line bg-brass" : "border-line-strong bg-surface3"
        )}
      >
        <span
          aria-hidden="true"
          className={cx(
            "inline-block h-3.5 w-3.5 rounded-full shadow-sm transition-transform duration-150",
            checked ? "translate-x-[18px] bg-brass-ink" : "translate-x-[2px] bg-muted"
          )}
        />
      </span>
    </button>
  );
}

function NoteList({ title, items, tone = "neutral" }) {
  if (!items?.length) return null;
  return (
    <div className="space-y-1">
      <p className={cx("text-[11.5px] font-medium", tone === "warn" ? "text-warn" : "text-muted")}>{title}</p>
      <ul className="flex flex-wrap gap-1">
        {items.map((item) => (
          <li key={item}>
            <code className="mono break-all rounded border border-line bg-surface2 px-1.5 py-px text-[11px] text-muted">
              {item}
            </code>
          </li>
        ))}
      </ul>
    </div>
  );
}

function ImportPreview({ draft, onSave, onCancel, error }) {
  const { skill, fileName, unsupported } = draft;
  const headingId = useId();
  return (
    <section
      aria-labelledby={headingId}
      className="rise space-y-3 rounded-xl border border-brass-line bg-surface p-4 shadow-card"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <p className="micro">Preview · {fileName}</p>
          <h3 id={headingId} className="mt-1 truncate text-[15px] font-semibold text-ink">
            {skill.name}
          </h3>
          {skill.description && <p className="mt-0.5 text-[12.5px] text-muted">{skill.description}</p>}
        </div>
        <Badge tone="neutral">{skill.body.length.toLocaleString()} / {LIMITS.body.toLocaleString()} chars</Badge>
      </div>
      <pre
        tabIndex={0}
        aria-label="Instructions that will be saved"
        className="mono max-h-64 overflow-auto whitespace-pre-wrap break-words rounded-lg border border-line bg-surface2 p-3 text-[12px] leading-relaxed text-ink"
      >
        {skill.body}
      </pre>
      <div className="space-y-2">
        <NoteList title="Ignored frontmatter (permissions and tools are not applied)" items={skill.ignoredKeys} />
        <NoteList title="Unsupported companion files (not imported or run)" items={unsupported} tone="warn" />
        <NoteList title="Referenced files (not opened)" items={skill.linkedFiles} />
        <NoteList title="Links (not followed)" items={skill.links} />
      </div>
      {error && (
        <p role="alert" className="text-[12.5px] text-danger">
          {error}
        </p>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button variant="ghost" size="sm" onClick={onCancel}>
          Cancel
        </Button>
        <Button variant="primary" size="sm" onClick={onSave}>
          Save to library
        </Button>
      </div>
    </section>
  );
}

function SkillRow({ skill, active, onToggleEnabled, onRemove }) {
  const [open, setOpen] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const bodyId = useId();
  return (
    <li className="group px-1 py-3 sm:px-2">
      <div className="flex items-start gap-3">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={bodyId}
          onClick={() => setOpen((v) => !v)}
          className="flex min-w-0 flex-1 items-start gap-2 rounded-md text-left"
        >
          <HiOutlineChevronDown
            aria-hidden="true"
            className={cx("mt-1 h-3.5 w-3.5 shrink-0 text-subtle transition-transform duration-150", !open && "-rotate-90")}
          />
          <span className="min-w-0">
            <span className="flex flex-wrap items-center gap-1.5">
              <span className={cx("text-[13.5px] font-medium", skill.enabled ? "text-ink" : "text-subtle")}>
                {skill.name}
              </span>
              <Badge tone={skill.builtin ? "neutral" : "brass"}>{skill.builtin ? "Built-in" : "Imported"}</Badge>
              {active && <Badge tone="ok">In use</Badge>}
              {skill.unsupported?.length > 0 && (
                <Badge tone="warn">{skill.unsupported.length} file{skill.unsupported.length === 1 ? "" : "s"} skipped</Badge>
              )}
            </span>
            {skill.description && (
              <span className="mt-0.5 block text-[12.5px] leading-snug text-muted">{skill.description}</span>
            )}
          </span>
        </button>
        <div className="flex shrink-0 items-center gap-1.5 pt-0.5">
          {!skill.builtin &&
            (confirming ? (
              <>
                <Button variant="danger" size="xs" onClick={() => onRemove(skill.id)}>
                  Remove
                </Button>
                <Button variant="ghost" size="xs" onClick={() => setConfirming(false)}>
                  Keep
                </Button>
              </>
            ) : (
              <IconButton label={`Remove ${skill.name}`} size="sm" tone="danger" onClick={() => setConfirming(true)}>
                <HiOutlineTrash className="h-3.5 w-3.5" aria-hidden="true" />
              </IconButton>
            ))}
          <Switch
            checked={skill.enabled}
            onChange={(value) => onToggleEnabled(skill.id, value)}
            label={`${skill.enabled ? "Turn off" : "Turn on"} ${skill.name}`}
          />
        </div>
      </div>
      <div id={bodyId} hidden={!open} className="mt-2 pl-5 sm:pl-6">
        <pre className="mono max-h-56 overflow-auto whitespace-pre-wrap break-words rounded-lg border border-line bg-surface2 p-3 text-[12px] leading-relaxed text-muted">
          {skill.body}
        </pre>
        {skill.unsupported?.length > 0 && (
          <div className="mt-2">
            <NoteList title="Skipped companion files" items={skill.unsupported} tone="warn" />
          </div>
        )}
      </div>
    </li>
  );
}

export function SkillsPanel({ className }) {
  const ws = useWorkspaceInternal();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState("all");
  const [draft, setDraft] = useState(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const fileInput = useRef(null);
  const searchId = useId();
  const helpId = useId();

  if (!ws) return null;

  const filtered = searchSkills(ws.skills, query).filter((s) =>
    filter === "on" ? s.enabled : filter === "imported" ? !s.builtin : true
  );

  async function onFiles(event) {
    const files = Array.from(event.target.files || []);
    event.target.value = "";
    setError("");
    setNotice("");
    setDraft(null);
    if (!files.length) return;
    const names = files.map((f) => f.webkitRelativePath || f.name);
    const { skillFile, unsupported, error: pickError } = classifyImportFiles(names);
    if (pickError || !skillFile) {
      setError(pickError || "Choose a SKILL.md file.");
      return;
    }
    const file = files[names.indexOf(skillFile)];
    if (file.size > LIMITS.file) {
      setError("The file is larger than 64 KB.");
      return;
    }
    let text;
    try {
      text = await file.text();
    } catch {
      setError("The file could not be read.");
      return;
    }
    const parsed = parseSkillFile(text);
    if (!parsed.ok) {
      setError(parsed.error);
      return;
    }
    setDraft({ skill: parsed.skill, fileName: file.name, unsupported });
  }

  function save() {
    const result = ws.importSkill(draft.skill, draft.unsupported);
    if (!result.ok) {
      setError(result.error);
      return;
    }
    setNotice(`Saved "${draft.skill.name}". It is on and ready to pick in Chat or Build.`);
    setDraft(null);
    setError("");
  }

  const selected = new Set(ws.selected);

  return (
    <div className={cx("mx-auto w-full max-w-thread space-y-5 px-4 py-6 sm:px-6", className)}>
      <div className="space-y-1.5">
        <h1 className="font-display text-[30px] leading-none tracking-[-0.01em] text-ink">Skills</h1>
        <p id={helpId} className="max-w-prose text-[13px] leading-relaxed text-muted">
          Skills are saved instructions. Turn one on here, then choose it from <strong className="font-medium text-ink">Skills</strong> above
          the message box in Chat or Build. You can use up to {LIMITS.selected} at once. Only the instruction text is
          sent with your request. Scripts and linked files are never run or opened.
        </p>
      </div>

      <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
        <div className="relative min-w-0 flex-1">
          <label htmlFor={searchId} className="sr-only">
            Search skills
          </label>
          <HiOutlineMagnifyingGlass
            aria-hidden="true"
            className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle"
          />
          <Input
            id={searchId}
            type="search"
            aria-label="Search skills"
            placeholder="Search by name or description"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            className="w-full pl-8"
          />
        </div>
        <div className="flex items-center gap-2">
          <Segmented options={FILTERS} value={filter} onChange={setFilter} label="Filter skills" />
          <Button variant="secondary" icon={HiOutlineArrowUpTray} onClick={() => fileInput.current?.click()}>
            Import SKILL.md
          </Button>
          <input
            ref={fileInput}
            type="file"
            multiple
            accept=".md,text/markdown,text/plain"
            className="sr-only"
            tabIndex={-1}
            aria-hidden="true"
            onChange={onFiles}
          />
        </div>
      </div>

      <div aria-live="polite" className="empty:hidden">
        {error && !draft && (
          <p role="alert" className="flex items-start gap-2 text-[12.5px] text-danger">
            <HiOutlineExclamationTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            {error}
          </p>
        )}
        {notice && <p className="text-[12.5px] text-ok">{notice}</p>}
      </div>

      {draft && (
        <ImportPreview
          draft={draft}
          error={error}
          onSave={save}
          onCancel={() => {
            setDraft(null);
            setError("");
          }}
        />
      )}

      <div>
        <p className="micro mb-1" aria-live="polite">
          {filtered.length} {filtered.length === 1 ? "skill" : "skills"}
        </p>
        {filtered.length ? (
          <ul className="divide-y divide-line border-y border-line">
            {filtered.map((skill) => (
              <SkillRow
                key={skill.id}
                skill={skill}
                active={selected.has(skill.id)}
                onToggleEnabled={ws.setEnabled}
                onRemove={ws.removeSkill}
              />
            ))}
          </ul>
        ) : (
          <p className="border-y border-line py-8 text-center text-[13px] text-muted">No skills match.</p>
        )}
      </div>
    </div>
  );
}
