// Shared "am I the entry point?" check for the Stage 3 scripts.
//
// Compares realpaths, not URL strings: on Windows a different drive-letter
// case (D:\… vs d:\…) or a path through a directory junction (the recorder
// staging trick) must still count as the same file — a string compare
// silently turns a direct run into a no-op in exactly those shapes. The
// comparison is case-insensitive on win32 only.
import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

export function isMainScript(metaUrl, argv1 = process.argv[1]) {
  if (!argv1) return false;
  try {
    const self = realpathSync(fileURLToPath(metaUrl));
    const entry = realpathSync(argv1);
    return process.platform === "win32" ? self.toLowerCase() === entry.toLowerCase() : self === entry;
  } catch {
    return false;
  }
}
