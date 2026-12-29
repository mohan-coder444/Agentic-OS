import { FcGoogle } from "react-icons/fc";
import { HiOutlineArrowPath } from "react-icons/hi2";
import {
  HiOutlineBolt,
  HiOutlineCpuChip,
  HiOutlineLockClosed,
  HiOutlineSquares2X2,
} from "react-icons/hi2";
import { Wordmark } from "../brand";
import ThemeToggle from "../ui/ThemeToggle";

const CAPABILITIES = [
  {
    icon: HiOutlineBolt,
    title: "One router, nine specialists",
    body: "Coding, search, PDF, slides, images — each request goes where it belongs.",
  },
  {
    icon: HiOutlineCpuChip,
    title: "Local models welcome",
    body: "Run a GGUF on the machine you already own, or reach for a hosted provider.",
  },
  {
    icon: HiOutlineSquares2X2,
    title: "Build, then preview",
    body: "Describe a site and get files you can read, edit, and download.",
  },
  {
    icon: HiOutlineLockClosed,
    title: "Private by default",
    body: "Threads stay in this deployment. Nothing is posted to a public feed.",
  },
];

export default function AuthScreen({
  onLogin,
  onCancel,
  loggingIn,
  waitingForBrowser,
  desktop = false,
  onStopAgent,
  stopping = false,
  stopError = "",
}) {
  return (
    <div
      className={
        // The page body does not scroll, so the small Tauri window needs its own scroll area.
        window.__TAURI_INTERNALS__
          ? "relative flex h-[100dvh] flex-col overflow-x-hidden overflow-y-auto bg-bg text-ink"
          : "relative flex min-h-[100dvh] flex-col overflow-hidden bg-bg text-ink"
      }
    >
      <div className="grain" aria-hidden="true" />
      <div className="ambient" aria-hidden="true" />

      <header className="relative z-10 flex h-14 shrink-0 items-center justify-between px-5 sm:px-8">
        <Wordmark size="md" tag />
        <ThemeToggle />
      </header>

      <main className="relative z-10 mx-auto grid w-full max-w-6xl flex-1 content-center items-center gap-12 px-5 pb-12 pt-4 sm:px-8 lg:grid-cols-[1.15fr_420px] lg:gap-20 lg:pb-20">
        <section className="max-w-xl rise">
          <h1 className="font-display text-[clamp(2.5rem,6.4vw,4.25rem)] leading-[0.97] tracking-[-0.022em] text-ink">
            Nine specialists.
            <br />
            <span className="italic text-brass">One conversation.</span>
          </h1>
          <p className="mt-5 max-w-md text-[14.5px] leading-relaxed text-muted">
            Nexus AI reads the intent behind your message and hands it to the right agent.
            Keep a coding session, a paper summary, and a slide deck in the same thread.
          </p>

          <ul className="mt-9 grid gap-x-8 gap-y-5 sm:grid-cols-2">
            {CAPABILITIES.map(({ icon: Icon, title, body }) => (
              <li key={title} className="flex gap-3">
                <span className="mt-0.5 grid h-7 w-7 shrink-0 place-items-center rounded-[7px] border border-line bg-surface text-brass">
                  <Icon className="h-3.5 w-3.5" aria-hidden="true" />
                </span>
                <div className="min-w-0">
                  <p className="text-[12.5px] font-medium tracking-[-0.005em] text-ink">{title}</p>
                  <p className="mt-0.5 text-[11.5px] leading-relaxed text-subtle">{body}</p>
                </div>
              </li>
            ))}
          </ul>
        </section>

        <section className="w-full rise">
          <div className="rounded-2xl border border-line bg-elev p-6 shadow-float sm:p-7">
            <p className="micro">Sign in</p>
            <h2 className="mt-2 font-display text-[31px] leading-none tracking-[-0.01em] text-ink">
              Welcome back
            </h2>
            <p className="mt-2.5 text-[13px] leading-relaxed text-muted">
              {desktop
                ? "Continue with your college Google account. Chrome opens for Google sign-in, then Nexus continues here."
                : "Continue with your college Google account to open your workspace."}
            </p>

            <button
              type="button"
              onClick={onLogin}
              disabled={loggingIn || stopping || Boolean(stopError)}
              className="mt-6 flex h-11 w-full items-center justify-center gap-2.5 rounded-[10px] bg-brass text-[13.5px] font-semibold text-brass-ink shadow-[0_1px_0_rgba(255,255,255,.18)_inset,0_10px_24px_-14px_var(--accent)] transition-colors duration-150 hover:bg-brass-hover active:translate-y-px disabled:cursor-not-allowed disabled:opacity-60"
            >
              {loggingIn ? (
                <>
                  <HiOutlineArrowPath className="h-4 w-4 animate-spin" aria-hidden="true" />
                  {desktop ? (waitingForBrowser ? "Waiting for Chrome…" : "Finishing sign-in…") : "Opening Google…"}
                </>
              ) : (
                <>
                  <FcGoogle className="h-[18px] w-[18px]" aria-hidden="true" />
                  Continue with Google
                </>
              )}
            </button>

            {waitingForBrowser && onCancel && (
              <button
                type="button"
                onClick={onCancel}
                className="mt-2 h-9 w-full rounded-[10px] text-[12px] font-medium text-muted transition-colors duration-150 hover:bg-surface2 hover:text-ink"
              >
                Cancel sign-in
              </button>
            )}

            {onStopAgent && (
              <>
                {/* Not disabled while stopping: that would drop keyboard focus. */}
                <button
                  type="button"
                  onClick={onStopAgent}
                  disabled={loggingIn}
                  aria-disabled={stopping}
                  aria-busy={stopping}
                  className="mt-2 flex h-11 w-full items-center justify-center gap-2 rounded-[10px] border border-line bg-surface2 text-[12.5px] font-medium text-ink transition-colors duration-150 hover:border-line-strong hover:bg-surface3 disabled:cursor-not-allowed disabled:opacity-60 aria-disabled:cursor-wait aria-disabled:opacity-60"
                >
                  {stopping && <HiOutlineArrowPath className="h-4 w-4 animate-spin" aria-hidden="true" />}
                  {stopping ? "Stopping agent…" : "Stop agent"}
                </button>
                <p role="status" className="sr-only">
                  {stopping ? "Stopping agent." : ""}
                </p>
              </>
            )}
            {stopError && (
              <p role="alert" className="mt-2 text-[12px] leading-relaxed text-danger">
                {stopError}
              </p>
            )}

            <div className="mt-5 h-px bg-line" />

            <p className="mt-4 text-[11px] leading-relaxed text-subtle">
              {desktop
                ? "Sign-in runs in Chrome, so Google sees a normal browser. The desktop app keeps the session."
                : "Cookie-based session. If the popup is blocked, allow popups for this site and try again."}
            </p>
          </div>

          <p className="mt-4 text-center text-[10px] uppercase tracking-[0.14em] text-subtle">
            Nexus AI · Multi-agent platform
          </p>
        </section>
      </main>
    </div>
  );
}
