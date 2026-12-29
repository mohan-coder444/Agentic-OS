import { useCallback, useEffect, useState } from "react";
import {
  HiOutlineArrowPath,
  HiOutlineCube,
  HiOutlineFolderOpen,
  HiOutlinePlay,
} from "react-icons/hi2";
import { Button } from "../ui/primitives";
import { Wordmark } from "../brand";
import { desktopBridge } from "../ui/desktopBridge";

const POLL_INTERVAL_MS = 2000;
const POLL_LIMIT_MS = 90000;

// A rejected bridge call is a failure the user has to see, not an unhandled
// rejection: the gate must never sit on "Checking the gateway…" with nothing
// to show and no way forward.
function failureMessage(error) {
  return error?.message || "The desktop bridge did not respond.";
}

// A ready answer can still carry the native Cookbook warning, and this screen
// is gone as soon as it is ready. Only the known sentences are passed on.
function cookbookWarning(detail) {
  const reason = /Cookbook forwarding is disabled: (.*)$/.exec(detail || "")?.[1];
  if (/^Another program is using port \d+\.$/.test(reason)) {
    return `${reason} Chat and sign-in still work. Free the port, then restart Nexus AI.`;
  }
  if (reason === "The Cookbook service could not start.") {
    return `${reason} Chat and sign-in still work. Restart Nexus AI to try again.`;
  }
  return "";
}

export default function ServicesGate({ onReady }) {
  const [status, setStatus] = useState({ reachable: false, detail: "", projectFolder: null });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  const refresh = useCallback(async () => {
    if (!desktopBridge) return;
    try {
      const result = await desktopBridge.status();
      setStatus(result);
      if (result.reachable) onReady?.(cookbookWarning(result.detail));
      return result;
    } catch (failure) {
      setError(failureMessage(failure));
      return null;
    }
  }, [onReady]);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const start = useCallback(async () => {
    if (!desktopBridge) return;
    setBusy(true);
    setError("");

    try {
      const started = await desktopBridge.startServices();
      if (!started.ok) {
        // Two distinct reasons mean "we need a project folder": it was never
        // configured, or the configured folder no longer exists. Both are fixed
        // the same way — ask the user to pick it.
        if (started.code === "no-project-folder" || started.code === "project-folder-missing") {
          const picked = await desktopBridge.pickProjectFolder();
          if (!picked.ok) {
            setError(picked.message);
            return;
          }
          setStatus((current) => ({ ...current, projectFolder: picked.projectFolder }));
          const retried = await desktopBridge.startServices();
          if (!retried.ok) {
            setError(retried.message);
            return;
          }
        } else {
          setError(started.message);
          return;
        }
      }

      // Poll until the gateway answers, then hand control back to the app.
      // The last probe detail is kept, so a timeout says what the probe last
      // saw rather than a generic failure.
      const deadline = Date.now() + POLL_LIMIT_MS;
      let lastDetail = "";
      while (Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
        const result = await desktopBridge.status();
        lastDetail = result.detail || lastDetail;
        // The visible status line follows the probe, so it never contradicts
        // the message the timeout reports.
        setStatus((current) => ({ ...current, detail: lastDetail }));
        if (result.reachable) {
          onReady?.(cookbookWarning(result.detail));
          return;
        }
      }
      setError(
        `The services started but the gateway did not become reachable in 90 seconds.` +
          (lastDetail ? ` Last check: ${lastDetail}` : "")
      );
    } catch (failure) {
      setError(failureMessage(failure));
    } finally {
      // The buttons come back whatever happened — a rejected call must not
      // leave the gate with every action disabled.
      setBusy(false);
    }
  }, [onReady]);

  const pickFolder = useCallback(async () => {
    if (!desktopBridge) return;
    try {
      const picked = await desktopBridge.pickProjectFolder();
      if (picked.ok) setStatus((current) => ({ ...current, projectFolder: picked.projectFolder }));
      else setError(picked.message);
    } catch (failure) {
      setError(failureMessage(failure));
    }
  }, []);

  return (
    <div className="relative flex min-h-[100dvh] flex-col items-center justify-center bg-bg px-6 py-12 text-ink">
      <div className="grain" aria-hidden="true" />
      <div className="ambient" aria-hidden="true" />

      <div className="relative z-10 w-full max-w-md text-center">
        <Wordmark size="lg" className="justify-center" />

        <span className="mx-auto mt-10 grid h-14 w-14 place-items-center rounded-2xl border border-brass-line bg-brass-soft text-brass">
          <HiOutlineCube className="h-6 w-6" aria-hidden="true" />
        </span>

        <h1 className="mt-6 font-display text-[34px] leading-tight tracking-[-0.01em] text-ink">
          Services are not running
        </h1>
        <p className="mx-auto mt-3 max-w-sm text-[13.5px] leading-relaxed text-muted">
          {window.__TAURI_INTERNALS__
            ? "Choose the folder with your Nexus AI configuration, then start services."
            : "Nexus AI runs its chat, agent and model services locally in Docker. Start them to continue."}
        </p>

        <p className="mono mt-4 text-[11.5px] text-subtle" data-testid="gateway-detail">
          {status.detail || "Checking the gateway…"}
        </p>

        {status.projectFolder && (
          <p className="mono mt-2 truncate text-[11px] text-subtle" data-testid="project-folder">
            {status.projectFolder}
          </p>
        )}

        {error && (
          <p className="mt-4 rounded-lg border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-3 py-2 text-[12px] leading-relaxed text-danger">
            {error}
          </p>
        )}

        <div className="mt-7 flex flex-wrap items-center justify-center gap-2">
          <Button variant="primary" icon={HiOutlinePlay} onClick={start} disabled={busy}>
            {busy ? "Starting…" : "Start services"}
          </Button>
          <Button variant="secondary" icon={HiOutlineArrowPath} onClick={refresh} disabled={busy}>
            Retry
          </Button>
          <Button variant="ghost" icon={HiOutlineFolderOpen} onClick={pickFolder} disabled={busy}>
            Choose project folder
          </Button>
        </div>

        <p className="mt-6 text-[11.5px] text-subtle">
          The gateway is expected at <span className="mono">http://localhost:8005</span>.
        </p>
      </div>
    </div>
  );
}
