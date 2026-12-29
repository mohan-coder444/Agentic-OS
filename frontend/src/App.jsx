import { useCallback, useEffect, useRef, useState } from "react";
import { useSelector, useDispatch } from "react-redux";
import { GoogleAuthProvider, signInWithPopup } from "firebase/auth";
import { AnimatePresence, motion } from "framer-motion";
import {
  HiOutlineArrowRightStartOnRectangle,
  HiOutlineBars3,
  HiOutlineChatBubbleLeftRight,
  HiOutlineCpuChip,
} from "react-icons/hi2";
import { auth } from "./firebase";
import api from "./axios";
import { setUserData, clearUserData } from "./slices/userSlice";
import Chat from "./components/Chat";
import Cookbook from "./components/Cookbook";
import ErrorBoundary from "./components/ErrorBoundary";
import AuthScreen from "./components/AuthScreen";
import ServicesGate from "./components/ServicesGate";
import { Wordmark, Avatar } from "./brand";
import { Segmented, IconButton, Skeleton } from "./ui/primitives";
import { desktopBridge, isDesktop } from "./ui/desktopBridge";
import ThemeToggle from "./ui/ThemeToggle";
import { useToast } from "./ui/toast";

const STOP_FAILED = "The agent did not stop. Sign-in is paused: try Stop agent again, or close Nexus AI and open it again.";

const TABS = [
  { value: "chat", label: "Chat", icon: HiOutlineChatBubbleLeftRight },
  { value: "cookbook", label: "Cookbook", icon: HiOutlineCpuChip },
];

function BootScreen() {
  return (
    <div className="relative grid min-h-[100dvh] place-items-center overflow-hidden bg-bg">
      <div className="ambient" aria-hidden="true" />
      <div className="relative z-10 flex flex-col items-center gap-6">
        <Wordmark size="lg" />
        <Skeleton className="h-[3px] w-40 rounded-full" />
        <p className="micro">Restoring session</p>
      </div>
    </div>
  );
}

function IdentityMenu({ user, onLogout }) {
  const [open, setOpen] = useState(false);
  const ref = useRef(null);

  useEffect(() => {
    if (!open) return undefined;
    const onDown = (event) => {
      if (ref.current && !ref.current.contains(event.target)) setOpen(false);
    };
    const onKey = (event) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const name = user?.name || user?.email || "Account";

  return (
    <div className="relative" ref={ref}>
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label="Account menu"
        className="flex items-center gap-2 rounded-full border border-transparent p-0.5 pl-2 transition-colors duration-150 hover:border-line hover:bg-surface"
      >
        <span className="hidden text-right leading-tight xl:block">
          <span className="block max-w-[170px] truncate text-[12px] font-medium text-ink">{name}</span>
          <span className="block max-w-[170px] truncate text-[10.5px] text-subtle">{user?.email}</span>
        </span>
        <Avatar user={user} size={30} />
      </button>

      <AnimatePresence>
        {open && (
          <motion.div
            role="menu"
            initial={{ opacity: 0, y: -6, scale: 0.985 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: -4, scale: 0.99 }}
            transition={{ duration: 0.16, ease: [0.22, 0.61, 0.36, 1] }}
            className="absolute right-0 top-[calc(100%+8px)] z-50 w-64 overflow-hidden rounded-xl border border-line bg-elev p-1 shadow-float"
          >
            <div className="px-3 py-2.5">
              <p className="truncate text-[12.5px] font-medium text-ink">{name}</p>
              {user?.email && <p className="mt-0.5 truncate text-[11px] text-subtle">{user.email}</p>}
            </div>
            <div className="my-1 h-px bg-line" />
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setOpen(false);
                onLogout();
              }}
              className="flex w-full items-center gap-2 rounded-lg px-3 py-2 text-left text-[12.5px] text-muted transition-colors duration-150 hover:bg-surface2 hover:text-danger"
            >
              <HiOutlineArrowRightStartOnRectangle className="h-4 w-4" aria-hidden="true" />
              Log out
            </button>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

function App() {
  const user = useSelector((state) => state.user.userData);
  const dispatch = useDispatch();
  const toast = useToast();
  const [booting, setBooting] = useState(true);
  const [loginPhase, setLoginPhase] = useState("idle");
  const loggingIn = loginPhase !== "idle";
  const [tab, setTab] = useState("chat");
  const [sidebarOpen, setSidebarOpen] = useState(false);
  // In a browser build there is no desktop bridge, so the gate is skipped and
  // the app goes straight to its own session check.
  const [servicesReady, setServicesReady] = useState(!isDesktop());

  const [stopping, setStopping] = useState(false);
  const [stopError, setStopError] = useState("");
  // Sign-in and Stop agent exclude each other and themselves, also for a call
  // that arrives before the next render.
  const authBusy = useRef(false);
  const shownWarning = useRef("");
  const warningToast = useRef(null);
  // A failed Stop has already withdrawn the agent: signing in would open a
  // workspace it cannot serve, so sign-in waits for Stop to succeed.
  const stopFailed = useRef(false);

  // Memoised so the gate's own effect does not re-fire on every render of App.
  const handleServicesReady = useCallback(
    (warning = "") => {
      if (warning && warning !== shownWarning.current) {
        toast.dismiss(warningToast.current);
        warningToast.current = toast.error("Cookbook unavailable", warning);
      }
      shownWarning.current = warning;
      setServicesReady(true);
    },
    [toast]
  );

  useEffect(() => {
    // Desktop: wait until the gateway answers before asking who the user is.
    // A failure here with the stack down means "unreachable", not "signed out".
    if (!servicesReady) return;
    let cancelled = false;
    api
      .get("/auth/me")
      .then((r) => {
        if (!cancelled) dispatch(setUserData(r.data.user));
      })
      .catch(() => {
        if (!cancelled) dispatch(clearUserData());
      })
      .finally(() => {
        if (!cancelled) setBooting(false);
      });
    return () => {
      cancelled = true;
    };
  }, [dispatch, servicesReady]);

  const handleLogin = async () => {
    // The busy check also prevents cancelled-popup-request from a double click.
    if (authBusy.current || stopFailed.current) return;
    authBusy.current = true;
    setLoginPhase(isDesktop() ? "browser" : "finishing");
    try {
      let idToken;
      if (isDesktop()) {
        // Google refuses its account chooser inside Electron's embedded user
        // agent, so the desktop app opens the real Chrome and hands the
        // resulting Firebase ID token back over a one-time loopback callback.
        const result = await desktopBridge.signIn();
        if (!result?.ok) {
          const code = result?.code;
          if (code === "cancelled") {
            toast.info("Sign-in cancelled", "Try again whenever you are ready.");
            return;
          }
          if (code === "expired") {
            toast.error("Sign-in timed out", "Finish signing in inside Chrome, then try again.");
            return;
          }
          if (code === "browser-unavailable") {
            toast.error("Could not open a browser", "Install Chrome, then try again.");
            return;
          }
          toast.error("Sign-in unavailable", "Restart Nexus AI and try again.");
          return;
        }
        idToken = result.idToken;
        setLoginPhase("finishing");
      } else {
        const result = await signInWithPopup(auth, new GoogleAuthProvider());
        idToken = await result.user.getIdToken();
      }
      if (!idToken) {
        console.error("login error: empty idToken");
        toast.error("Login failed", "Firebase returned an empty ID token — try again.");
        return;
      }
      const res = await api.post("/auth/google", { idToken });
      dispatch(setUserData(res.data.user));
      toast.success("Signed in", "Your workspace is ready.");
    } catch (err) {
      // ignore cancelled-popup-request (user double-clicked) — Firebase bug with network change is retried silently
      if (err.code === "auth/cancelled-popup-request" || err.code === "auth/popup-closed-by-user") {
        console.warn("popup cancelled/closed:", err.code);
        return;
      }
      if (err.code === "auth/internal-error" && err.message.includes("Pending promise")) {
        console.warn("Firebase internal, retry once...");
        return; // user can click again
      }
      const serverMsg = err.response?.data?.message;
      const serverErr = err.response?.data?.error;
      const status = err.response?.status;
      // Only the outcome is logged. The Axios error object carries the
      // request config, and for /auth/google that config holds the Firebase
      // ID token in its body.
      console.error("login error:", { code: err.code, status, serverMsg, serverErr });
      toast.error(
        serverMsg ? `Login failed (${status})` : "Login failed",
        serverMsg
          ? `${serverMsg}${serverErr ? ` — ${serverErr}` : ""}`
          : `Check the popup blocker and your network, then try again. (${err.code || err.message})`
      );
    } finally {
      authBusy.current = false;
      setLoginPhase("idle");
    }
  };

  const handleCancelLogin = async () => {
    try {
      await desktopBridge?.cancelSignIn?.();
    } catch {
      // The pending call resolves as cancelled; nothing else to do here.
    }
  };

  // Stops the agent only. Success returns to the start screen, and the next
  // Start checks the session as the first one did.
  const handleStopAgent = async () => {
    if (authBusy.current) return;
    authBusy.current = true;
    setStopping(true);
    setStopError("");
    try {
      const result = await desktopBridge.stopServices();
      stopFailed.current = !result?.ok;
      if (result?.ok) {
        toast.dismiss(warningToast.current);
        shownWarning.current = "";
        setBooting(true);
        setServicesReady(false);
      } else {
        setStopError(STOP_FAILED);
      }
    } catch {
      stopFailed.current = true;
      setStopError(STOP_FAILED);
    } finally {
      authBusy.current = false;
      setStopping(false);
    }
  };

  const handleLogout = async () => {
    try {
      await api.post("/auth/logout");
    } catch (err) {
      console.warn("logout request failed:", err.message);
    }
    dispatch(clearUserData());
    setTab("chat");
    setSidebarOpen(false);
    toast.info("Signed out", "See you next time.");
  };

  // The gate comes first: while the stack is down there is no session to
  // restore, and the boot probe would fail and clear the user.
  if (isDesktop() && !servicesReady) {
    return <ServicesGate onReady={handleServicesReady} />;
  }

  if (booting) return <BootScreen />;

  if (!user) {
    return (
      <AuthScreen
        onLogin={handleLogin}
        onCancel={handleCancelLogin}
        loggingIn={loggingIn}
        waitingForBrowser={loginPhase === "browser"}
        desktop={isDesktop()}
        onStopAgent={window.__TAURI_INTERNALS__ ? handleStopAgent : undefined}
        stopping={stopping}
        stopError={stopError}
      />
    );
  }

  return (
    <div className="relative flex h-[100dvh] flex-col overflow-hidden bg-bg text-ink">
      <div className="grain" aria-hidden="true" />
      <div className="ambient" aria-hidden="true" />

      <header
        className="relative z-30 flex h-14 shrink-0 items-center gap-2 border-b border-line px-2.5 backdrop-blur-xl sm:gap-3 sm:px-4"
        style={{ background: "color-mix(in srgb, var(--bg-elev) 88%, transparent)" }}
      >
        <IconButton
          label={sidebarOpen ? "Close sidebar" : "Open sidebar"}
          className="lg:hidden"
          onClick={() => setSidebarOpen((open) => !open)}
        >
          <HiOutlineBars3 className="h-4 w-4" />
        </IconButton>

        <Wordmark tag />

        <Segmented
          className="ml-0.5 sm:ml-2"
          label="Primary"
          options={TABS}
          value={tab}
          onChange={(value) => {
            setTab(value);
            setSidebarOpen(false);
          }}
          compact
        />

        <div className="flex-1" />

        <span className="hidden items-center gap-2 rounded-full border border-line bg-surface px-2.5 py-1 text-[11px] text-muted lg:inline-flex">
          <span className="font-medium text-ink">Nexus</span>
          <span className="h-2.5 w-px bg-line-strong" aria-hidden="true" />
          <span className="mono text-[10.5px]">5 services</span>
        </span>

        <ThemeToggle />
        <IdentityMenu user={user} onLogout={handleLogout} />
      </header>

      <div className="relative z-10 min-h-0 flex-1">
        <ErrorBoundary name={tab === "cookbook" ? "Cookbook" : "Chat"}>
          {tab === "cookbook" ? (
            <Cookbook />
          ) : (
            <Chat
              sidebarOpen={sidebarOpen}
              onSidebarOpenChange={setSidebarOpen}
              onLogout={handleLogout}
            />
          )}
        </ErrorBoundary>
      </div>
    </div>
  );
}

export default App;
