export const CORTEX_MONACO_THEME = "cortex-dark";

let defined = false;

/**
 * One dark code theme for both app themes. Code reads like printed
 * documentation even in light mode — warm graphite, brass keywords,
 * sage strings. Defined once per Monaco instance.
 */
export function defineCortexTheme(monaco) {
  if (defined) return;
  defined = true;
  monaco.editor.defineTheme(CORTEX_MONACO_THEME, {
    base: "vs-dark",
    inherit: true,
    rules: [
      { token: "", foreground: "E4E0D8" },
      { token: "comment", foreground: "7E7C75", fontStyle: "italic" },
      { token: "string", foreground: "8FD3A6" },
      { token: "number", foreground: "E7B75C" },
      { token: "keyword", foreground: "D9A441" },
      { token: "tag", foreground: "D9A441" },
      { token: "attribute.name", foreground: "C9C4B8" },
      { token: "attribute.value", foreground: "8FD3A6" },
      { token: "delimiter", foreground: "8C8A83" },
      { token: "type", foreground: "C9C4B8" },
      { token: "variable", foreground: "E4E0D8" },
    ],
    colors: {
      "editor.background": "#0C0E11",
      "editor.foreground": "#E4E0D8",
      "editorLineNumber.foreground": "#4A4D55",
      "editorLineNumber.activeForeground": "#9C9A93",
      "editor.selectionBackground": "#2A2F37",
      "editor.inactiveSelectionBackground": "#22272F",
      "editorCursor.foreground": "#D9A441",
      "editorIndentGuide.background1": "#1A1E24",
      "editorIndentGuide.activeBackground1": "#2E343D",
      "editorWidget.background": "#14171C",
      "editorWidget.border": "rgba(237,234,228,.1)",
      "scrollbarSlider.background": "rgba(237,234,228,.09)",
      "scrollbarSlider.hoverBackground": "rgba(237,234,228,.16)",
    },
  });
}

export const EDITOR_OPTIONS = {
  readOnly: true,
  minimap: { enabled: false },
  fontSize: 12,
  lineHeight: 1.75,
  wordWrap: "on",
  scrollBeyondLastLine: false,
  renderLineHighlight: "none",
  // Generated code is shown for reading, not linting: no red squiggles and no
  // marker strip down the right edge.
  renderValidationDecorations: "off",
  overviewRulerLanes: 0,
  hideCursorInOverviewRuler: true,
  padding: { top: 14, bottom: 14 },
  scrollbar: { verticalScrollbarSize: 10, horizontalScrollbarSize: 10 },
  fontFamily: '"Geist Mono Variable", ui-monospace, Consolas, monospace',
  fontLigatures: false,
};
