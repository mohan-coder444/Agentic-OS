import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";

const SETTINGS_FILE = "settings.json";

// Where the settings file lives.
//
// Inside the app this is Electron's userData directory, passed in by
// main.js as NEXUS_USER_DATA. From plain Node — the test suite, or a
// script run by hand — it falls back to a temporary directory so nothing
// touches the real user profile.
function settingsDir() {
  if (process.env.NEXUS_SETTINGS_DIR) return resolve(process.env.NEXUS_SETTINGS_DIR);
  // Electron's userData path when running inside the app; a temp path when
  // exercised from plain Node.
  if (process.env.NEXUS_USER_DATA) return resolve(process.env.NEXUS_USER_DATA);
  return join(tmpdir(), "nexus-ai-desktop");
}

function settingsFile() {
  return join(settingsDir(), SETTINGS_FILE);
}

export async function getSettings() {
  try {
    const raw = await readFile(settingsFile(), "utf8");
    const parsed = JSON.parse(raw);
    return { projectFolder: parsed.projectFolder || null };
  } catch {
    return { projectFolder: null };
  }
}

export async function setProjectFolder(folder) {
  await mkdir(settingsDir(), { recursive: true });
  await writeFile(settingsFile(), JSON.stringify({ projectFolder: folder }, null, 2), "utf8");
}
