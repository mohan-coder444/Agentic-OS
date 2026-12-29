import { dirname } from "node:path";

// Child processes get only what a build tool needs, so nothing else in the
// shell (tokens, VITE_* values, cargo overrides) can reach them.
const TOOL_ENVIRONMENT = new Set(
  [
    "SystemRoot", "WINDIR", "ComSpec", "PATHEXT", "OS", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE",
    "SystemDrive", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles",
    "CommonProgramFiles(x86)", "CommonProgramW6432", "ALLUSERSPROFILE", "PUBLIC", "TEMP", "TMP", "USERPROFILE",
    "HOMEDRIVE", "HOMEPATH", "APPDATA", "LOCALAPPDATA", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
  ].map((name) => name.toLowerCase())
);

export function toolEnv(env) {
  const child = {};
  let path = "";
  for (const [key, value] of Object.entries(env)) {
    if (key.toLowerCase() === "path") path = value;
    else if (TOOL_ENVIRONMENT.has(key.toLowerCase())) child[key] = value;
  }
  // desktop/src-tauri/build.rs runs `node`.
  child.PATH = `${dirname(process.execPath)};${path}`;
  return child;
}
