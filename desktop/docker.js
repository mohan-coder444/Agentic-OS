import { spawn } from "node:child_process";
import { statSync } from "node:fs";

const TIMEOUT_MS = 300000;

// Turns a failed compose run into one of the three states the gate
// distinguishes: the binary is missing, the daemon is not running, or
// compose itself failed.
export function classifyDockerError({ code, stderr }) {
  const text = String(stderr || "");
  if (code === "ENOENT") {
    return {
      ok: false,
      code: "docker-missing",
      message: "Docker Desktop is not installed on this machine.",
    };
  }
  if (/cannot connect to the docker daemon|docker daemon is not running/i.test(text)) {
    return {
      ok: false,
      code: "docker-not-running",
      message: "Docker Desktop is not running. Start it and try again.",
    };
  }
  return {
    ok: false,
    code: "compose-failed",
    message: text.trim() || "docker compose failed.",
  };
}

// Whether the project folder is still there. Spawning docker in a folder
// that has been moved or deleted fails with ENOENT — the same code a missing
// binary produces — so the folder is checked first and the two are never
// confused.
function projectFolderExists(projectFolder) {
  try {
    return statSync(projectFolder).isDirectory();
  } catch {
    return false;
  }
}

// Runs `docker <args>` in the project folder and captures both streams.
//
// The binary is spawned directly rather than through a shell: on Windows a
// shell reports a missing `docker` as a non-zero exit with a "not
// recognized" message on stderr, which cannot be told apart from a genuine
// compose failure. Spawning directly makes the missing-binary case surface
// as ENOENT, which `classifyDockerError` can recognise.
function runCompose(projectFolder, args) {
  return new Promise((resolvePromise) => {
    const child = spawn("docker", args, { cwd: projectFolder });
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => {
      child.kill();
      resolvePromise({
        code: 1,
        stdout,
        stderr: "docker compose timed out after 5 minutes.",
      });
    }, TIMEOUT_MS);

    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stderr.on("data", (chunk) => (stderr += chunk));
    child.on("error", (error) => {
      clearTimeout(timer);
      resolvePromise({ code: error.code || 1, stdout, stderr: error.message });
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      resolvePromise({ code, stdout, stderr });
    });
  });
}

export async function startServices(projectFolder) {
  if (!projectFolder) {
    return {
      ok: false,
      code: "no-project-folder",
      message: "Choose the Nexus AI project folder first.",
    };
  }
  if (!projectFolderExists(projectFolder)) {
    return {
      ok: false,
      code: "project-folder-missing",
      message: "The project folder no longer exists. Choose it again.",
    };
  }
  const result = await runCompose(projectFolder, ["compose", "up", "-d"]);
  if (result.code !== 0) return classifyDockerError(result);
  return { ok: true, code: "started", message: "Nexus AI services are starting." };
}

export async function stopServices(projectFolder) {
  if (!projectFolder) {
    return {
      ok: false,
      code: "no-project-folder",
      message: "No project folder is configured.",
    };
  }
  if (!projectFolderExists(projectFolder)) {
    return {
      ok: false,
      code: "project-folder-missing",
      message: "The project folder no longer exists. Choose it again.",
    };
  }
  const result = await runCompose(projectFolder, ["compose", "stop"]);
  if (result.code !== 0) return classifyDockerError(result);
  return { ok: true, code: "stopped", message: "Nexus AI services stopped." };
}
