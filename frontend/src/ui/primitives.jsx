import { forwardRef } from "react";
import { HiOutlineChevronDown } from "react-icons/hi2";

export function cx(...parts) {
  return parts.filter(Boolean).join(" ");
}

const BASE =
  "inline-flex select-none items-center justify-center gap-1.5 whitespace-nowrap font-medium transition-colors duration-150 disabled:cursor-not-allowed disabled:opacity-45";

const BUTTON_VARIANTS = {
  primary:
    "bg-brass text-brass-ink shadow-[0_1px_0_rgba(255,255,255,.18)_inset] hover:bg-brass-hover active:translate-y-px",
  secondary:
    "border border-line bg-surface2 text-ink hover:border-line-strong hover:bg-surface3 active:translate-y-px",
  ghost: "border border-transparent text-muted hover:bg-surface2 hover:text-ink",
  danger:
    "border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] text-danger hover:border-danger active:translate-y-px",
  accentSoft: "border border-brass-line bg-brass-soft text-brass hover:bg-surface3",
};

const BUTTON_SIZES = {
  xs: "h-6 rounded-md px-2 text-[10.5px]",
  sm: "h-7 rounded-[7px] px-2.5 text-[11.5px]",
  md: "h-[34px] rounded-lg px-3.5 text-[13px]",
  lg: "h-10 rounded-[10px] px-4 text-[13.5px]",
};

export const Button = forwardRef(function Button(
  { variant = "secondary", size = "md", icon: Icon, iconRight: IconRight, className, children, ...props },
  ref
) {
  const iconSize = size === "xs" || size === "sm" ? "h-3 w-3" : "h-3.5 w-3.5";
  return (
    <button
      ref={ref}
      type="button"
      className={cx(BASE, BUTTON_VARIANTS[variant], BUTTON_SIZES[size], className)}
      {...props}
    >
      {Icon && <Icon className={iconSize} aria-hidden="true" />}
      {children}
      {IconRight && <IconRight className={iconSize} aria-hidden="true" />}
    </button>
  );
});

const ICON_SIZES = { xs: "h-6 w-6", sm: "h-7 w-7", md: "h-8 w-8", lg: "h-9 w-9" };

export const IconButton = forwardRef(function IconButton(
  { label, size = "md", tone = "muted", className, children, ...props },
  ref
) {
  return (
    <button
      ref={ref}
      type="button"
      aria-label={label}
      title={label}
      className={cx(
        "grid shrink-0 place-items-center rounded-[9px] border border-transparent transition-colors duration-150 active:translate-y-px",
        ICON_SIZES[size],
        tone === "danger"
          ? "text-subtle hover:bg-surface3 hover:text-danger"
          : "text-muted hover:bg-surface2 hover:text-ink",
        className
      )}
      {...props}
    >
      {children}
    </button>
  );
});

export function Segmented({ options, value, onChange, label, className, compact = false }) {
  return (
    <div
      role="tablist"
      aria-label={label}
      className={cx(
        "inline-flex items-center gap-0.5 rounded-[11px] border border-line bg-surface2 p-[3px]",
        className
      )}
    >
      {options.map((option) => {
        const Icon = option.icon;
        const active = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            role="tab"
            aria-selected={active}
            aria-label={option.label}
            onClick={() => onChange(option.value)}
            className={cx(
              "inline-flex h-7 items-center gap-1.5 rounded-lg px-3 text-[13px] font-medium transition-colors duration-150",
              active
                ? "border border-line bg-surface text-ink shadow-[0_1px_2px_rgba(0,0,0,.22)]"
                : "border border-transparent text-muted hover:text-ink"
            )}
          >
            {Icon && <Icon className={cx("h-3.5 w-3.5", active && "text-brass")} aria-hidden="true" />}
            <span className={compact ? "hidden sm:inline" : undefined}>{option.label}</span>
          </button>
        );
      })}
    </div>
  );
}

export function Pill({ active = false, icon: Icon, className, children, ...props }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      className={cx(
        "inline-flex h-[29px] shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border px-2.5 text-[11.5px] font-medium transition-colors duration-150",
        active
          ? "border-brass-line bg-brass-soft text-brass"
          : "border-transparent text-subtle hover:bg-surface2 hover:text-ink",
        className
      )}
      {...props}
    >
      {Icon && <Icon className="h-3.5 w-3.5" aria-hidden="true" />}
      {children}
    </button>
  );
}

export const inputClass =
  "rounded-lg border border-line bg-surface px-3 text-[13px] text-ink outline-none transition-colors duration-150 placeholder:text-subtle focus:border-brass-line focus:ring-[3px] focus:ring-brass-soft";

// `w-full` and `w-24` both set width, and which one wins depends on where each
// utility lands in the stylesheet — not on class order. So callers that pass a
// width or a flex basis opt out of the default full width explicitly.
const SIZED = /(^|\s)(w-|min-w-|max-w-|flex-|basis-|grow)/;

export const Input = forwardRef(function Input({ className, ...props }, ref) {
  return (
    <input
      ref={ref}
      className={cx(inputClass, "h-9", SIZED.test(className || "") ? null : "w-full", className)}
      {...props}
    />
  );
});

export const Textarea = forwardRef(function Textarea({ className, ...props }, ref) {
  return (
    <textarea
      ref={ref}
      className={cx(
        "w-full resize-none rounded-lg border border-line bg-surface px-3 py-2 text-[13px] leading-relaxed text-ink outline-none transition-colors duration-150 placeholder:text-subtle focus:border-brass-line focus:ring-[3px] focus:ring-brass-soft",
        className
      )}
      {...props}
    />
  );
});

export function Select({ className, children, ...props }) {
  return (
    <div className={cx("relative inline-flex min-w-0", className)}>
      <select
        className="h-9 w-full appearance-none rounded-lg border border-line bg-surface pl-3 pr-8 text-[12.5px] text-ink outline-none transition-colors duration-150 focus:border-brass-line focus:ring-[3px] focus:ring-brass-soft"
        {...props}
      >
        {children}
      </select>
      <HiOutlineChevronDown
        className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-subtle"
        aria-hidden="true"
      />
    </div>
  );
}

const BADGE_TONES = {
  neutral: "border-line bg-surface2 text-muted",
  brass: "border-brass-line bg-brass-soft text-brass",
  ok: "border-[color:var(--success-line)] bg-[color:var(--success-soft)] text-ok",
  warn: "border-[color:var(--warning-line)] bg-[color:var(--warning-soft)] text-warn",
  danger: "border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] text-danger",
};

export function Badge({ tone = "neutral", className, children }) {
  return (
    <span
      className={cx(
        "inline-flex items-center gap-1 rounded-[5px] border px-1.5 py-px text-[10px] font-medium tracking-[0.04em]",
        BADGE_TONES[tone] || BADGE_TONES.neutral,
        className
      )}
    >
      {children}
    </span>
  );
}

export function Dot({ tone = "ok", className }) {
  const color = tone === "danger" ? "bg-danger" : tone === "warn" ? "bg-warn" : "bg-ok";
  return (
    <span
      aria-hidden="true"
      className={cx("inline-block h-1.5 w-1.5 shrink-0 rounded-full", color, className)}
    />
  );
}

export function Skeleton({ className }) {
  return <div className={cx("shimmer rounded-md", className)} aria-hidden="true" />;
}

export function EmptyState({ icon: Icon, title, body, children, className, headingLevel = 3 }) {
  const Heading = `h${headingLevel}`;
  return (
    <div className={cx("flex flex-col items-center justify-center gap-3 px-6 py-12 text-center", className)}>
      {Icon && (
        <span className="grid h-11 w-11 place-items-center rounded-xl border border-brass-line bg-brass-soft text-brass">
          <Icon className="h-5 w-5" aria-hidden="true" />
        </span>
      )}
      <Heading className="font-display text-[24px] leading-tight tracking-[-0.01em] text-ink">{title}</Heading>
      {body && <p className="max-w-sm text-[13px] leading-relaxed text-muted">{body}</p>}
      {children}
    </div>
  );
}
