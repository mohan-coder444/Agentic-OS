import typography from "@tailwindcss/typography";

/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{js,jsx}"],
  theme: {
    extend: {
      colors: {
        bg: "var(--bg)",
        elev: "var(--bg-elev)",
        surface: "var(--surface)",
        surface2: "var(--surface-2)",
        surface3: "var(--surface-3)",
        line: "var(--border)",
        "line-strong": "var(--border-strong)",
        ink: "var(--text)",
        muted: "var(--text-muted)",
        subtle: "var(--text-subtle)",
        brass: {
          DEFAULT: "var(--accent)",
          hover: "var(--accent-hover)",
          ink: "var(--accent-ink)",
          soft: "var(--accent-soft)",
          line: "var(--accent-line)",
        },
        ok: "var(--success)",
        warn: "var(--warning)",
        danger: "var(--danger)",
        code: "var(--code-bg)",
      },
      borderColor: {
        DEFAULT: "var(--border)",
        line: "var(--border)",
        strong: "var(--border-strong)",
      },
      fontFamily: {
        sans: ['"Geist Variable"', "ui-sans-serif", "system-ui", "-apple-system", '"Segoe UI"', "sans-serif"],
        display: ['"Instrument Serif"', "Georgia", "serif"],
        mono: ['"Geist Mono Variable"', "ui-monospace", '"Cascadia Code"', "Consolas", "monospace"],
      },
      boxShadow: {
        card: "var(--shadow)",
        float: "var(--shadow-lg)",
      },
      maxWidth: {
        thread: "830px",
        prose: "66ch",
      },
      transitionTimingFunction: {
        out: "cubic-bezier(.22,.61,.36,1)",
      },
      keyframes: {
        rise: {
          from: { opacity: "0", transform: "translateY(7px)" },
          to: { opacity: "1", transform: "none" },
        },
      },
      animation: {
        rise: "rise .42s cubic-bezier(.22,.61,.36,1) both",
      },
    },
  },
  plugins: [typography],
};
