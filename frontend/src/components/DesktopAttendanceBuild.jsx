import { useCallback, useEffect, useRef, useState } from "react";
import {
  HiOutlineArrowPath,
  HiOutlineCheckCircle,
  HiOutlinePlay,
  HiOutlineShieldCheck,
  HiOutlineXCircle,
} from "react-icons/hi2";
import { Badge, Button, Dot, IconButton, Skeleton, Textarea, cx } from "../ui/primitives";

// The two demo records the owner-scoped store understands. The main process
// validates both names and both statuses again, so this list is a label set,
// not an authority.
const STUDENTS = [
  { name: "Alex Demo", slug: "alex" },
  { name: "Blair Demo", slug: "blair" },
];

const STATUS_LABELS = { present: "Present", absent: "Absent" };

// Every failure the bridge can report is one of these stable codes. The raw
// code is always shown, beside a plain-language sentence, so a support report
// and a screenshot say the same thing.
const CODE_MESSAGES = {
  "not-authenticated": "Your session is no longer valid. Sign in again, then reopen the project.",
  "stale-snapshot": "The project changed before this request. Reopen the project and try again.",
  "unsupported-input": "The request was not accepted. Check the brief and try again.",
  "verification-failed": "The requested change did not pass the isolated checks.",
  "verification-unavailable": "Verification could not run. The previous revision is still active.",
  busy: "Another change is already being verified for this account.",
};

function statusTone(status) {
  if (status === "present") return "ok";
  if (status === "absent") return "warn";
  return "neutral";
}

function CodeNotice({ code, className, testId = "attendance-code" }) {
  if (!code) return null;
  return (
    <p className={cx("mt-1 flex flex-wrap items-center gap-2 text-[11.5px] text-muted", className)}>
      <code
        className="mono rounded-[5px] border border-line bg-surface2 px-1.5 py-0.5 text-[10.5px] text-ink"
        data-testid={testId}
      >
        {code}
      </code>
      <span className="min-w-0">{CODE_MESSAGES[code] || "The request did not complete."}</span>
    </p>
  );
}

function CheckList({ checks }) {
  if (!Array.isArray(checks) || checks.length === 0) return null;
  return (
    <ul className="mt-3 grid gap-1 sm:grid-cols-2" aria-label="Verification checks">
      {checks.map((check) => (
        <li
          key={check.name}
          data-testid="attendance-check"
          data-check={check.name}
          data-ok={check.ok ? "true" : "false"}
          className="flex items-center gap-2 rounded-md border border-line bg-surface px-2 py-1.5"
        >
          {check.ok ? (
            <HiOutlineCheckCircle className="h-3.5 w-3.5 shrink-0 text-ok" aria-hidden="true" />
          ) : (
            <HiOutlineXCircle className="h-3.5 w-3.5 shrink-0 text-danger" aria-hidden="true" />
          )}
          <span className="mono min-w-0 flex-1 truncate text-[10.5px] text-muted">{check.name}</span>
          <span className={cx("text-[10px] font-medium", check.ok ? "text-ok" : "text-danger")}>
            {check.ok ? "ok" : "failed"}
          </span>
        </li>
      ))}
    </ul>
  );
}

/**
 * DesktopAttendanceBuild — the local, owner-scoped attendance project.
 *
 * This screen exists only when the preload bridge exposes all three attendance
 * calls; the browser build renders nothing from this module. Every decision
 * behind the screen is made in the main process: the owner comes from the
 * gateway session, the candidate from the reviewed template, and the verdict
 * from an isolated Docker run.
 *
 * The renderer keeps one rule of its own: a reply is only allowed to touch
 * state while the request that started it is still the current one. Unmount,
 * reload and account switch all advance `generationRef`, so a slow verification
 * from a previous screen can never repaint the current one.
 */
export default function DesktopAttendanceBuild({ bridge, onClose }) {
  const [snapshot, setSnapshot] = useState(null);
  const [loading, setLoading] = useState(true);
  const [openError, setOpenError] = useState("");
  const [reloadKey, setReloadKey] = useState(0);
  const [saving, setSaving] = useState("");
  const [actionError, setActionError] = useState("");
  const [brief, setBrief] = useState("");
  const [outcome, setOutcome] = useState(null);
  const [runCount, setRunCount] = useState(0);
  const generationRef = useRef(0);

  const editing = outcome?.pending === true;

  // Opening re-reads the current snapshot from the bridge every time the
  // screen mounts or is explicitly refreshed.
  useEffect(() => {
    const generation = ++generationRef.current;
    let cancelled = false;
    const current = () => !cancelled && generationRef.current === generation;

    setLoading(true);
    setOpenError("");
    setSnapshot(null);
    setOutcome(null);
    setActionError("");

    bridge
      .attendanceOpen()
      .then((result) => {
        if (!current()) return;
        if (result?.ok && result.snapshot) {
          setSnapshot(result.snapshot);
        } else {
          setOpenError(result?.code || "verification-unavailable");
        }
      })
      .catch(() => {
        if (current()) setOpenError("verification-unavailable");
      })
      .finally(() => {
        if (current()) setLoading(false);
      });

    return () => {
      cancelled = true;
      generationRef.current += 1;
    };
  }, [bridge, reloadKey]);

  const saveRecord = useCallback(
    async (student, status) => {
      if (!snapshot || saving || editing) return;
      const generation = generationRef.current;
      const current = () => generationRef.current === generation;
      setSaving(`${student}:${status}`);
      setActionError("");
      try {
        const result = await bridge.attendanceSave({
          snapshotId: snapshot.snapshotId,
          record: { student, status },
        });
        if (!current()) return;
        if (result?.ok && result.snapshot) {
          setSnapshot(result.snapshot);
        } else {
          setActionError(result?.code || "verification-unavailable");
        }
      } catch {
        if (current()) setActionError("verification-unavailable");
      } finally {
        if (current()) setSaving("");
      }
    },
    [bridge, editing, saving, snapshot],
  );

  const submitBrief = useCallback(async () => {
    const request = brief.trim();
    if (!snapshot || !request || editing || saving) return;
    const generation = generationRef.current;
    const current = () => generationRef.current === generation;
    const run = runCount + 1;
    setRunCount(run);
    setActionError("");
    setOutcome({ run, pending: true, ok: false, code: "", checks: [] });
    try {
      const result = await bridge.attendanceEdit({
        snapshotId: snapshot.snapshotId,
        brief: request,
      });
      if (!current()) return;
      if (result?.ok && result.snapshot) {
        // A successful edit advances the active revision; the rows are kept as
        // the store returned them.
        setSnapshot(result.snapshot);
        setOutcome({ run, pending: false, ok: true, code: "", checks: result.checks || [] });
        setBrief("");
      } else {
        // A rejection leaves the previous snapshot — and its revision — in
        // place, so the card below still names what is actually active.
        setOutcome({
          run,
          pending: false,
          ok: false,
          code: result?.code || "verification-unavailable",
          checks: result?.checks || [],
        });
      }
    } catch {
      if (current()) {
        setOutcome({ run, pending: false, ok: false, code: "verification-unavailable", checks: [] });
      }
    }
  }, [bridge, brief, editing, runCount, saving, snapshot]);

  const records = snapshot?.records || [];
  const recordFor = (name) => records.find((record) => record.student === name);

  return (
    <section
      data-testid="attendance-workspace"
      aria-label="Local attendance project"
      className="flex h-full min-h-0 flex-col bg-bg"
    >
      {/* ── header ── */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-2 sm:px-4">
        <span className="grid h-7 w-7 place-items-center rounded-lg border border-brass-line bg-brass-soft text-brass">
          <HiOutlineShieldCheck className="h-4 w-4" aria-hidden="true" />
        </span>
        <span className="text-[13px] font-semibold tracking-[-0.005em] text-ink">
          Local attendance project
        </span>
        <span className="hidden min-w-0 flex-1 truncate text-[11.5px] text-subtle sm:block">
          Owner-scoped snapshot · verified in an isolated runner
        </span>
        <span className="flex-1 sm:hidden" />
        <IconButton
          label="Reload snapshot"
          size="sm"
          onClick={() => setReloadKey((key) => key + 1)}
          disabled={loading || editing || !!saving}
          data-testid="attendance-refresh"
        >
          <HiOutlineArrowPath className={cx("h-3.5 w-3.5", loading && "animate-spin")} />
        </IconButton>
        <Button variant="secondary" size="sm" onClick={onClose} data-testid="attendance-close">
          Back to Build
        </Button>
      </div>

      <div className="scroll-none min-h-0 flex-1 overflow-y-auto px-3 py-4 sm:px-6">
        <div className="mx-auto flex max-w-4xl flex-col gap-3">
          {/* ── active snapshot ── */}
          <div className="rounded-xl border border-line bg-surface px-3 py-3 sm:px-4">
            <div className="flex flex-wrap items-center gap-2">
              <span className="micro text-[9.5px]">Active revision</span>
              <Badge tone={snapshot?.revisionId === "base" ? "neutral" : "brass"}>
                {snapshot?.revisionId === "base" ? "base" : "published"}
              </Badge>
              <span className="flex-1" />
              <span className="inline-flex items-center gap-1.5 text-[10.5px] text-subtle">
                <Dot tone={snapshot ? "ok" : "warn"} />
                {loading ? "Reading snapshot…" : snapshot ? "Snapshot loaded" : "Snapshot unavailable"}
              </span>
            </div>

            {loading && !snapshot ? (
              <Skeleton className="mt-2 h-4 w-64" />
            ) : openError ? (
              <div className="mt-2">
                <p className="text-[12px] text-muted">The snapshot could not be opened.</p>
                <CodeNotice code={openError} testId="attendance-open-code" />
              </div>
            ) : (
              <>
                <p
                  data-testid="attendance-revision"
                  className="mono mt-2 break-all text-[11px] leading-relaxed text-ink"
                >
                  {snapshot?.revisionId || "—"}
                </p>
                <p className="mono mt-1 break-all text-[10px] text-subtle">
                  snapshot {snapshot?.snapshotId || "—"}
                </p>
              </>
            )}
          </div>

          {/* ── saved rows ── */}
          <div className="rounded-xl border border-line bg-surface px-3 py-3 sm:px-4">
            <div className="flex items-center gap-2">
              <span className="micro text-[9.5px]">Saved records</span>
              <span className="flex-1" />
              <span className="text-[10.5px] text-subtle">
                {records.length} row{records.length === 1 ? "" : "s"}
              </span>
            </div>
            {records.length === 0 ? (
              <p className="mt-2 text-[12px] text-subtle">
                No saved records yet. Save one of the demo records below.
              </p>
            ) : (
              <ul className="mt-2 divide-y divide-[color:var(--border)]">
                {records.map((record) => {
                  const slug = STUDENTS.find((student) => student.name === record.student)?.slug;
                  return (
                    <li
                      key={record.student}
                      data-testid={slug ? `attendance-row-${slug}` : "attendance-row"}
                      className="flex items-center gap-2 py-2 first:pt-0 last:pb-0"
                    >
                      <span className="min-w-0 flex-1 truncate text-[12.5px] text-ink">
                        {record.student}
                      </span>
                      <Badge tone={statusTone(record.status)}>{STATUS_LABELS[record.status] || record.status}</Badge>
                      {slug && (
                        <span
                          data-testid={`attendance-status-${slug}`}
                          data-status={record.status}
                          className="sr-only"
                        />
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
          </div>

          {/* ── demo records ── */}
          <div className="rounded-xl border border-line bg-surface px-3 py-3 sm:px-4">
            <span className="micro text-[9.5px]">Save a demo record</span>
            <div className="mt-2 grid gap-2 sm:grid-cols-2">
              {STUDENTS.map((student) => {
                const record = recordFor(student.name);
                return (
                  <div
                    key={student.slug}
                    className="flex flex-wrap items-center gap-2 rounded-lg border border-line bg-surface2 px-2.5 py-2"
                  >
                    <span className="min-w-0 flex-1 truncate text-[12px] text-ink">{student.name}</span>
                    {["present", "absent"].map((status) => {
                      const busy = saving === `${student.name}:${status}`;
                      const active = record?.status === status;
                      return (
                        <Button
                          key={status}
                          size="xs"
                          variant={active ? "accentSoft" : "secondary"}
                          data-testid={`attendance-save-${student.slug}-${status}`}
                          onClick={() => saveRecord(student.name, status)}
                          disabled={loading || !!saving || editing || !snapshot}
                        >
                          {busy ? "Saving…" : STATUS_LABELS[status]}
                        </Button>
                      );
                    })}
                  </div>
                );
              })}
            </div>
            {actionError && (
              <div className="mt-2">
                <p className="text-[11.5px] text-danger" data-testid="attendance-error">
                  {actionError}
                </p>
                <CodeNotice code={actionError} className="text-danger" testId="attendance-error-code" />
              </div>
            )}
          </div>

          {/* ── brief ── */}
          <form
            className="rounded-xl border border-line bg-surface px-3 py-3 sm:px-4"
            onSubmit={(event) => {
              event.preventDefault();
              submitBrief();
            }}
          >
            <div className="flex flex-wrap items-center gap-2">
              <span className="micro text-[9.5px]">Request a change</span>
              <span className="flex-1" />
              <span className="text-[10.5px] text-subtle">Reviewed templates only · local model</span>
            </div>
            <Textarea
              data-testid="attendance-brief"
              aria-label="Attendance brief"
              className="mt-2"
              rows={3}
              maxLength={2000}
              value={brief}
              onChange={(event) => setBrief(event.target.value)}
              placeholder="Describe the attendance view you want — e.g. see only the students who missed class"
              disabled={!snapshot || editing}
            />
            <div className="mt-2 flex flex-wrap items-center gap-2">
              <span className="min-w-0 flex-1 text-[10.5px] leading-snug text-subtle">
                The pinned local model chooses one reviewed view. A change becomes active only after the
                isolated checks pass; verification can take a few minutes.
              </span>
              <Button
                type="submit"
                variant="primary"
                size="sm"
                icon={HiOutlinePlay}
                data-testid="attendance-submit"
                disabled={!snapshot || !brief.trim() || editing || !!saving}
              >
                {editing ? "Verifying…" : "Submit brief"}
              </Button>
            </div>
          </form>

          {/* ── outcome ── */}
          {outcome && (
            <div
              data-testid="attendance-outcome"
              data-run={String(outcome.run)}
              data-pending={outcome.pending ? "true" : "false"}
              data-ok={outcome.ok ? "true" : "false"}
              className={cx(
                "rounded-xl border px-3 py-3 sm:px-4",
                outcome.pending
                  ? "border-line bg-surface2"
                  : outcome.ok
                    ? "border-[color:var(--success-line)] bg-[color:var(--success-soft)]"
                    : "border-[color:var(--danger-line)] bg-[color:var(--danger-soft)]",
              )}
            >
              <div className="flex flex-wrap items-center gap-2">
                {outcome.pending ? (
                  <span className="micro text-[9.5px]">Verifying</span>
                ) : outcome.ok ? (
                  <span className="inline-flex items-center gap-1.5 text-[12px] font-semibold text-ok">
                    <HiOutlineCheckCircle className="h-4 w-4" aria-hidden="true" /> Change active
                  </span>
                ) : (
                  <span className="inline-flex items-center gap-1.5 text-[12px] font-semibold text-danger">
                    <HiOutlineXCircle className="h-4 w-4" aria-hidden="true" /> Change rejected
                  </span>
                )}
                <span className="flex-1" />
                {!outcome.pending && !outcome.ok && outcome.code && (
                  <code
                    data-testid="attendance-code"
                    className="mono rounded-[5px] border border-[color:var(--danger-line)] bg-surface px-1.5 py-0.5 text-[10.5px] text-ink"
                  >
                    {outcome.code}
                  </code>
                )}
              </div>

              {outcome.pending ? (
                <p className="mt-2 text-[11.5px] leading-relaxed text-muted">
                  Running the isolated checks. The previous revision stays active until this finishes.
                </p>
              ) : (
                <>
                  {!outcome.ok && (
                    <p className="mt-1.5 text-[11.5px] leading-relaxed text-ink">
                      {CODE_MESSAGES[outcome.code] || "The request did not complete."} The previous
                      active revision is unchanged.
                    </p>
                  )}
                  {outcome.ok && (
                    <p className="mt-1.5 text-[11.5px] leading-relaxed text-ink">
                      The new revision is now the active snapshot for this account.
                    </p>
                  )}
                  <CheckList checks={outcome.checks} />
                </>
              )}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
