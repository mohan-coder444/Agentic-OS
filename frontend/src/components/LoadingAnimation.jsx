import { useEffect, useState } from "react";
import { AnimatePresence, motion } from "framer-motion";
import { cx } from "../ui/primitives";

// Cycles through phase phrases so waits over 2s feel like progress, not a hang.
// AnimatePresence swaps them with a scale/fade so it reads as animation, not a jump.
const PHASES = ["Thinking", "Analyzing", "Generating", "Almost there"];

export default function LoadingAnimation({ compact = false }) {
  const [levelIndex, setLevelIndex] = useState(0);

  useEffect(() => {
    const id = setInterval(() => {
      setLevelIndex((prev) => (prev + 1) % PHASES.length);
    }, 1400);
    return () => clearInterval(id);
  }, []);

  return (
    <div
      className={cx("inline-flex items-center gap-3", compact ? "py-1" : "py-1.5")}
      role="status"
      aria-live="polite"
      aria-label="Generating response"
    >
      <span className="flex items-center gap-1" aria-hidden="true">
        {[0, 1, 2].map((i) => (
          <motion.span
            key={i}
            className="h-1.5 w-1.5 rounded-full bg-brass"
            initial={{ scale: 0.6, opacity: 0.35 }}
            animate={{ scale: [0.6, 1, 0.6], opacity: [0.35, 1, 0.35] }}
            transition={{
              duration: 1.1,
              repeat: Infinity,
              ease: "easeInOut",
              delay: i * 0.15,
            }}
          />
        ))}
      </span>
      <AnimatePresence mode="wait">
        <motion.span
          key={levelIndex}
          initial={{ opacity: 0, y: 4 }}
          animate={{ opacity: 1, y: 0 }}
          exit={{ opacity: 0, y: -4 }}
          transition={{ duration: 0.22 }}
          className={cx("text-muted", compact ? "text-[11px]" : "text-[12px]")}
        >
          {PHASES[levelIndex]}…
        </motion.span>
      </AnimatePresence>
    </div>
  );
}
