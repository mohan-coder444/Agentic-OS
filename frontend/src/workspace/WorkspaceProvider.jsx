import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  addImportedSkill,
  allSkills,
  buildWorkspaceContext,
  emptyLibrary,
  loadLibrary,
  normalizeToolResult,
  pruneSelection,
  removeImportedSkill,
  saveLibrary,
  setSkillEnabled,
  toggleSelection,
} from "./skills.js";

const WorkspaceContext = createContext(null);

function browserStorage() {
  try {
    return typeof window !== "undefined" ? window.localStorage : null;
  } catch {
    return null;
  }
}

// Library and enable flags persist per owner. Selections and attached tool
// results live only in memory, so a new account or a reload starts clean.
export function WorkspaceProvider({ owner, children }) {
  const storage = useRef(browserStorage());
  const [state, setState] = useState(() => ({ owner, library: loadLibrary(storage.current, owner) }));
  const [selected, setSelected] = useState([]);
  const [toolResult, setToolResult] = useState(null);

  if (state.owner !== owner) {
    setState({ owner, library: loadLibrary(storage.current, owner) });
    setSelected([]);
    setToolResult(null);
  }
  const library = state.owner === owner ? state.library : emptyLibrary();

  useEffect(() => {
    saveLibrary(storage.current, state.owner, state.library);
  }, [state]);

  const updateLibrary = useCallback(
    (next) => {
      setState((prev) => ({ ...prev, library: next }));
      setSelected((prev) => pruneSelection(next, prev));
    },
    []
  );

  const importSkill = useCallback(
    (parsed, unsupported) => {
      const result = addImportedSkill(library, parsed, unsupported);
      if (result.ok) updateLibrary(result.library);
      return result;
    },
    [library, updateLibrary]
  );

  const removeSkill = useCallback((id) => updateLibrary(removeImportedSkill(library, id)), [library, updateLibrary]);
  const setEnabled = useCallback((id, value) => updateLibrary(setSkillEnabled(library, id, value)), [library, updateLibrary]);

  const toggleSkill = useCallback(
    (id) => {
      const result = toggleSelection(library, selected, id);
      setSelected(result.selected);
      return result;
    },
    [library, selected]
  );

  const clearSkills = useCallback(() => setSelected([]), []);

  const attachResult = useCallback((label, text) => {
    const result = normalizeToolResult(label, text);
    if (!result) return false;
    setToolResult(result);
    return true;
  }, []);

  const clearResult = useCallback(() => setToolResult(null), []);

  const value = useMemo(() => {
    const skills = allSkills(library);
    return {
      owner,
      skills,
      selected: pruneSelection(library, selected),
      toolResult,
      workspaceContext: buildWorkspaceContext(library, selected, toolResult),
      importSkill,
      removeSkill,
      setEnabled,
      toggleSkill,
      clearSkills,
      attachResult,
      clearResult,
    };
  }, [owner, library, selected, toolResult, importSkill, removeSkill, setEnabled, toggleSkill, clearSkills, attachResult, clearResult]);

  return <WorkspaceContext.Provider value={value}>{children}</WorkspaceContext.Provider>;
}

const INERT = Object.freeze({
  workspaceContext: undefined,
  attachResult: () => false,
  clearResult: () => {},
});

export function useWorkspace() {
  const ctx = useContext(WorkspaceContext);
  if (!ctx) return INERT;
  return { workspaceContext: ctx.workspaceContext, attachResult: ctx.attachResult, clearResult: ctx.clearResult };
}

export function useWorkspaceInternal() {
  return useContext(WorkspaceContext);
}
