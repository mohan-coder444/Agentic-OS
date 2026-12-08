import { cx } from "./ui/primitives";

const SIZES = { sm: "text-[19px]", md: "text-[23px]", lg: "text-[27px]", xl: "text-[34px]" };

export function Wordmark({ size = "md", tag = false, className }) {
  return (
    <span className={cx("flex items-baseline gap-[5px] whitespace-nowrap", className)}>
      <span className={cx("font-display leading-none tracking-[-0.012em] text-ink", SIZES[size])}>Nexus</span>
      <span className={cx("font-display italic leading-none text-brass", SIZES[size])}>AI</span>
      {tag && (
        <span className="ml-2 hidden items-center gap-2 text-[9.5px] uppercase tracking-[0.16em] text-subtle xl:inline-flex">
          <span className="h-3 w-px bg-line" aria-hidden="true" />
          Multi-agent platform
        </span>
      )}
    </span>
  );
}

export function initials(user) {
  const source = (user?.name || user?.email || "User").trim();
  const words = source.split(/[\s._-]+/).filter(Boolean);
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return (words[0][0] + words[1][0]).toUpperCase();
}

export function Avatar({ user, size = 30, className }) {
  if (user?.avatar) {
    return (
      <img
        src={user.avatar}
        alt=""
        width={size}
        height={size}
        className={cx("shrink-0 rounded-full border border-line-strong object-cover", className)}
        style={{ width: size, height: size }}
      />
    );
  }
  return (
    <span
      aria-hidden="true"
      className={cx(
        "grid shrink-0 place-items-center rounded-full border border-line-strong bg-surface2 font-semibold tracking-[0.02em] text-brass",
        className
      )}
      style={{ width: size, height: size, fontSize: Math.round(size * 0.36) }}
    >
      {initials(user)}
    </span>
  );
}

export function Mark({ size = 27 }) {
  return (
    <span
      aria-hidden="true"
      className="grid shrink-0 place-items-center rounded-lg border border-brass-line bg-brass-soft font-display leading-none text-brass"
      style={{ width: size, height: size, fontSize: Math.round(size * 0.56), paddingBottom: 2 }}
    >
      N
    </span>
  );
}
