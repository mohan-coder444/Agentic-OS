import { useEffect } from "react";
import { AnimatePresence, motion } from "framer-motion";
import { HiOutlineXMark } from "react-icons/hi2";
import { cx, IconButton } from "./primitives";

const SIZES = { sm: "sm:max-w-sm", md: "sm:max-w-lg", lg: "sm:max-w-2xl", xl: "sm:max-w-4xl" };

// The icon chip carries the meaning of the dialog: brass for neutral context,
// danger red when the confirm below it deletes something.
const ICON_TONES = {
  brass: "border-brass-line bg-brass-soft text-brass",
  danger: "border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] text-danger",
};

export default function Modal({
  open,
  onClose,
  title,
  description,
  icon: Icon,
  iconTone = "brass",
  children,
  footer,
  size = "md",
  className,
  bodyClassName,
}) {
  useEffect(() => {
    if (!open) return undefined;
    const onKey = (event) => {
      if (event.key === "Escape") onClose?.();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  return (
    <AnimatePresence>
      {open && (
        <motion.div
          className="fixed inset-0 z-[70] flex items-end justify-center sm:items-center sm:p-4"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.18 }}
        >
          <div
            className="absolute inset-0 bg-black/55 backdrop-blur-[3px]"
            onClick={onClose}
            aria-hidden="true"
          />
          <motion.div
            role="dialog"
            aria-modal="true"
            aria-label={typeof title === "string" ? title : undefined}
            initial={{ opacity: 0, y: 18, scale: 0.985 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 10, scale: 0.99 }}
            transition={{ duration: 0.22, ease: [0.22, 0.61, 0.36, 1] }}
            className={cx(
              "relative flex max-h-[92vh] w-full flex-col overflow-hidden rounded-t-2xl border border-line bg-elev shadow-float sm:rounded-2xl",
              SIZES[size],
              className
            )}
          >
            {(title || Icon) && (
              <div className="flex items-start gap-3 border-b border-line px-5 py-4">
                {Icon && (
                  <span
                    className={cx(
                      "mt-0.5 grid h-8 w-8 shrink-0 place-items-center rounded-lg border",
                      ICON_TONES[iconTone] || ICON_TONES.brass
                    )}
                  >
                    <Icon className="h-4 w-4" aria-hidden="true" />
                  </span>
                )}
                <div className="min-w-0 flex-1">
                  <h2 className="text-[14.5px] font-semibold tracking-[-0.005em] text-ink">{title}</h2>
                  {description && (
                    <p className="mt-0.5 text-[12px] leading-relaxed text-muted">{description}</p>
                  )}
                </div>
                <IconButton label="Close dialog" size="sm" onClick={onClose}>
                  <HiOutlineXMark className="h-4 w-4" />
                </IconButton>
              </div>
            )}
            <div className={cx("min-h-0 flex-1 overflow-y-auto px-5 py-4", bodyClassName)}>{children}</div>
            {footer && (
              <div className="flex flex-wrap items-center justify-end gap-2 border-t border-line bg-surface/40 px-5 py-3">
                {footer}
              </div>
            )}
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
