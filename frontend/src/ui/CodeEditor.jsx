import Editor, { loader } from "@monaco-editor/react";
import * as monaco from "monaco-editor/esm/vs/editor/edcore.main.js";
import "monaco-editor/esm/vs/basic-languages/html/html.contribution.js";
import "monaco-editor/esm/vs/basic-languages/css/css.contribution.js";
import "monaco-editor/esm/vs/basic-languages/javascript/javascript.contribution.js";
import EditorWorker from "monaco-editor/esm/vs/editor/editor.worker.js?worker";
import { CORTEX_MONACO_THEME, EDITOR_OPTIONS, defineCortexTheme } from "./monaco";

// @monaco-editor/react fetches Monaco from the jsDelivr CDN by default, which
// leaves the Code tab stuck on "Loading…" without internet. Hand it the copy
// from node_modules instead. Only the core editor and three Monarch grammars
// are included: the code is read-only with validation off, so the language
// services (and their workers) would be dead weight.
//
// Callers load this module with React.lazy, so Monaco becomes its own chunk
// and does not grow the initial bundle.
self.MonacoEnvironment = { getWorker: () => new EditorWorker() };
loader.config({ monaco });

export default function CodeEditor(props) {
  return (
    <Editor
      height="100%"
      theme={CORTEX_MONACO_THEME}
      beforeMount={defineCortexTheme}
      options={EDITOR_OPTIONS}
      {...props}
    />
  );
}
