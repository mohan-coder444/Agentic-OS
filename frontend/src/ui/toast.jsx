import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence, motion } from "framer-motion";
import {
  HiOutlineCheckCircle,
  HiOutlineExclamationTriangle,
  HiOutlineInformationCircle,
  HiOutlineXMark,
} from "react-icons/hi2";
import { cx, IconButton } from "./primitives";

const ToastContext = createContext(null);

const TONE = {
  success: { icon: HiOutlineCheckCircle, color: "text-ok" },
  error: { icon: HiOutlineExclamationTriangle, color: "text-danger" },
  info: { icon: HiOutlineInformationCircle, color: "text-brass" },
};

let counter = 0;

export function ToastProvider({ children }) {
  const [toasts, setToasts] = useState([]);
  const timers = useRef(new Map());

  const dismiss = useCallback((id) => {
    setToasts((current) => current.filter((t) => t.id !== id));
    const timer = timers.current.get(id);
    if (timer) {
      clearTimeout(timer);
      timers.current.delete(id);
    }
  }, []);

  const push = useCallback(
    (tone, title, description, ttl = 5000) => {
      const id = ++counter;
      setToasts((current) => [...current.slice(-2), { id, tone, title, description }]);
      timers.current.set(
        id,
        setTimeout(() => dismiss(id), ttl)
      );
      return id;
    },
    [dismiss]
  );

  useEffect(() => {
    const map = timers.current;
    return () => {
      map.forEach(clearTimeout);
      map.clear();
    };
  }, []);

  const toast = useMemo(
    () => ({
      push,
      dismiss,
      success: (title, description) => push("success", title, description),
      error: (title, description) => push("error", title, description, 7000),
      info: (title, description) => push("info", title, description),
    }),
    [push, dismiss]
  );

  return (
    <ToastContext.Provider value={toast}>
      {children}
      <div
        className="pointer-events-none fixed right-3 top-[64px] z-[80] flex w-[min(370px,calc(100vw-1.5rem))] flex-col gap-2 sm:right-4"
        aria-live="polite"
        aria-atomic="false"
      >
        <AnimatePresence initial={false}>
          {toasts.map((t) => {
            const tone = TONE[t.tone] || TONE.info;
            const Icon = tone.icon;
            return (
              <motion.div
                key={t.id}
                layout
                initial={{ opacity: 0, y: -8, scale: 0.985 }}
                animate={{ opacity: 1, y: 0, scale: 1 }}
                exit={{ opacity: 0, x: 12, scale: 0.985 }}
                transition={{ duration: 0.22, ease: [0.22, 0.61, 0.36, 1] }}
                className="pointer-events-auto flex items-start gap-3 rounded-xl border border-line bg-elev px-3.5 py-3 shadow-float"
              >
                <Icon className={cx("mt-0.5 h-4 w-4 shrink-0", tone.color)} aria-hidden="true" />
                <div className="min-w-0 flex-1">
                  <p className="text-[12.5px] font-medium leading-snug text-ink">{t.title}</p>
                  {t.description && (
                    <p className="mt-0.5 break-words text-[11.5px] leading-relaxed text-muted">
                      {t.description}
                    </p>
                  )}
                </div>
                <IconButton label="Dismiss notification" size="xs" onClick={() => dismiss(t.id)}>
                  <HiOutlineXMark className="h-3.5 w-3.5" />
                </IconButton>
              </motion.div>
            );
          })}
        </AnimatePresence>
      </div>
    </ToastContext.Provider>
  );
}

export function useToast() {
  const ctx = useContext(ToastContext);
  if (!ctx) throw new Error("useToast must be used inside <ToastProvider>");
  return ctx;
}
