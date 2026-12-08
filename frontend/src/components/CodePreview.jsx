import { HiOutlineArrowPath, HiOutlineEye } from "react-icons/hi2";

const FENCE = /```([\w+-]*)[ \t]*\r?\n([\s\S]*?)```/g;
const MARKUP = /<html|<body|<head|<div|<section|<main|<header|<article|<!DOCTYPE/i;

// Wraps a stylesheet in a demo page so a CSS-only answer still shows something.
const CSS_DEMO = (css) => `<!DOCTYPE html><html><head><meta charset="UTF-8"><style>${css}</style></head><body style="font-family: sans-serif; padding: 20px; background: #f5f7fa;"><h2 style="color: #4361ee;">Dashboard Preview</h2><div style="display: grid; grid-template-columns: repeat(auto-fit, minmax(250px, 1fr)); gap: 20px; margin-top: 20px;"><div style="background: white; padding: 20px; border-radius: 10px; box-shadow: 0 4px 6px rgba(0,0,0,0.1);"><h3>Revenue</h3><p style="font-size: 24px; font-weight: 700;">$12,345</p></div><div style="background: white; padding: 20px; border-radius: 10px;"><h3>Users</h3><p style="font-size: 24px; font-weight: 700;">1,234</p></div></div></body></html>`;

/**
 * Renders an inline preview when an answer contains a webpage.
 *
 * Only HTML fenced blocks count. A ```conf or ```python block is prose, not a
 * document — rendering those in an iframe produced a blank white card.
 */
export default function CodePreview({ content }) {
  const blocks = [...content.matchAll(FENCE)].map((m) => ({
    lang: (m[1] || "").toLowerCase(),
    body: m[2].trim(),
  }));

  let html = null;

  const htmlBlock = blocks.find(
    (b) => MARKUP.test(b.body) && ["", "html", "htm"].includes(b.lang)
  );
  if (htmlBlock) {
    html = htmlBlock.body;
  } else if (
    blocks.length === 0 &&
    (content.includes("<!DOCTYPE") || content.includes("<html"))
  ) {
    // Raw HTML pasted without fences — take the document span.
    const start = content.indexOf("<");
    const end = content.lastIndexOf("</html>");
    html = end > start ? content.slice(start, end + 7) : content.slice(start);
  } else {
    // A stylesheet on its own still deserves a preview.
    const cssBlock = blocks.find(
      (b) => b.lang === "css" && (b.body.includes("display: grid") || b.body.includes(".stats-grid"))
    );
    if (cssBlock) html = CSS_DEMO(cssBlock.body);
  }

  if (!html || html.trim().length < 50) return null;

  return (
    <div className="mt-3 overflow-hidden rounded-xl border border-line bg-surface shadow-card">
      <div className="flex items-center gap-2 border-b border-line bg-surface2 px-3 py-1.5">
        <HiOutlineEye className="h-3 w-3 text-brass" aria-hidden="true" />
        <span className="text-[9.5px] uppercase tracking-[0.12em] text-subtle">Live preview</span>
        <div className="flex-1" />
        <HiOutlineArrowPath className="h-3 w-3 text-subtle" aria-hidden="true" />
      </div>
      <iframe
        title="Code preview"
        srcDoc={html}
        className="h-[300px] w-full border-none bg-white"
        sandbox="allow-scripts"
      />
    </div>
  );
}
