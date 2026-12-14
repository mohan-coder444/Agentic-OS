import { useEffect, useId, useRef, useState } from "react";
import { HiOutlineBookOpen, HiOutlineChevronDown, HiOutlineWrenchScrewdriver, HiOutlineXMark } from "react-icons/hi2";
import { cx } from "../ui/primitives";
import { LIMITS } from "./skills.js";
import { useWorkspaceInternal } from "./WorkspaceProvider.jsx";

function Chip({ icon: Icon, label, onRemove, removeLabel }) {
  return (
    <span className="inline-flex h-[26px] max-w-[14rem] items-center gap-1 rounded-full border border-brass-line bg-brass-soft pl-2 pr-0.5 text-[11.5px] font-medium text-brass">
      <Icon className="h-3 w-3 shrink-0" aria-hidden="true" />
      <span className="truncate">{label}</span>
      <button
        type="button"
        onClick={onRemove}
        aria-label={removeLabel}
        title={removeLabel}
        className="grid h-5 w-5 shrink-0 place-items-center rounded-full hover:bg-surface3"
      >
        <HiOutlineXMark className="h-3 w-3" aria-hidden="true" />
      </button>
    </span>
  );
}

export function ContextBar({ className, placement = "above" }) {
  const ws = useWorkspaceInternal();
  const [open, setOpen] = useState(false);
  const [message, setMessage] = useState("");
  const menuId = useId();
  const hintId = useId();
  const wrapper = useRef(null);
  const trigger = useRef(null);

  useEffect(() => {
    if (!open) return undefined;
    const onDown = (event) => {
      if (wrapper.current && !wrapper.current.contains(event.target)) setOpen(false);
    };
    document.addEventListener("pointerdown", onDown);
    return () => document.removeEventListener("pointerdown", onDown);
  }, [open]);

  if (!ws) return null;

  const enabled = ws.skills.filter((s) => s.enabled);
  const byId = new Map(ws.skills.map((s) => [s.id, s]));
  const chosen = ws.selected.map((id) => byId.get(id)).filter(Boolean);
  const full = chosen.length >= LIMITS.selected;
  const hasAny = chosen.length > 0 || !!ws.toolResult;

  function toggle(id) {
    const result = ws.toggleSkill(id);
    setMessage(result.error || "");
  }

  function onMenuKey(event) {
    if (event.key === "Escape") {
      event.preventDefault();
      setOpen(false);
      trigger.current?.focus();
    }
  }

  return (
    <div
      ref={wrapper}
      role="group"
      aria-label="Workspace context"
      className={cx("relative flex min-w-0 flex-wrap items-center gap-1.5", className)}
    >
      <button
        ref={trigger}
        type="button"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        onKeyDown={onMenuKey}
        aria-describedby={hintId}
        onClick={() => setOpen((v) => !v)}
        className={cx(
          "inline-flex h-[26px] items-center gap-1 rounded-full border px-2.5 text-[11.5px] font-medium transition-colors duration-150",
          open ? "border-line-strong bg-surface2 text-ink" : "border-line text-muted hover:bg-surface2 hover:text-ink"
        )}
      >
        <HiOutlineBookOpen className="h-3.5 w-3.5" aria-hidden="true" />
        Skills
        {chosen.length > 0 && <span className="mono text-[10.5px] text-brass">{chosen.length}/{LIMITS.selected}</span>}
        <HiOutlineChevronDown className={cx("h-3 w-3 transition-transform duration-150", open && "rotate-180")} aria-hidden="true" />
      </button>
      <span id={hintId} className="sr-only">
        Choose up to {LIMITS.selected} skills to send as instructions with your next requests.
      </span>

      {chosen.map((skill) => (
        <Chip
          key={skill.id}
          icon={HiOutlineBookOpen}
          label={skill.name}
          onRemove={() => toggle(skill.id)}
          removeLabel={`Stop using ${skill.name}`}
        />
      ))}

      {ws.toolResult && (
        <Chip
          icon={HiOutlineWrenchScrewdriver}
          label={ws.toolResult.label}
          onRemove={ws.clearResult}
          removeLabel={`Remove attached result ${ws.toolResult.label}`}
        />
      )}

      {hasAny && (
        <button
          type="button"
          onClick={() => {
            ws.clearSkills();
            ws.clearResult();
            setMessage("");
          }}
          className="h-[26px] rounded-full px-2 text-[11.5px] text-subtle hover:bg-surface2 hover:text-ink"
        >
          Clear all
        </button>
      )}

      {open && (
        <div
          id={menuId}
          onKeyDown={onMenuKey}
          className={cx("absolute left-0 z-30 w-[min(20rem,calc(100vw-2rem))] rounded-xl border border-line bg-elev p-2 shadow-float",
            placement === "below" ? "top-full mt-2" : "bottom-full mb-2")}
        >
          <fieldset>
            <legend className="micro px-1.5 pb-1.5 pt-0.5">
              Use with this request · {chosen.length}/{LIMITS.selected}
            </legend>
            {enabled.length ? (
              <ul className="max-h-64 space-y-0.5 overflow-auto">
                {enabled.map((skill) => {
                  const checked = ws.selected.includes(skill.id);
                  return (
                    <li key={skill.id}>
                      <label
                        className={cx(
                          "flex cursor-pointer items-start gap-2 rounded-lg px-1.5 py-1.5 hover:bg-surface2",
                          !checked && full && "cursor-not-allowed opacity-50"
                        )}
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          disabled={!checked && full}
                          onChange={() => toggle(skill.id)}
                          className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-[color:var(--accent)]"
                        />
                        <span className="min-w-0">
                          <span className="block truncate text-[12.5px] font-medium text-ink">{skill.name}</span>
                          {skill.description && (
                            <span className="block truncate text-[11.5px] text-muted">{skill.description}</span>
                          )}
                        </span>
                      </label>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <p className="px-1.5 py-2 text-[12px] text-muted">No skills are on. Turn some on in the Skills library.</p>
            )}
          </fieldset>
          {full && <p className="px-1.5 pt-1.5 text-[11.5px] text-muted">Limit reached. Remove one to pick another.</p>}
        </div>
      )}

      <span role="status" aria-live="polite" className={cx("text-[11.5px] text-warn", !message && "sr-only")}>
        {message}
      </span>
    </div>
  );
}
