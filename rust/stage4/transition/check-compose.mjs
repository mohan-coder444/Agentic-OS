// Config-only check of the Stage 4 Compose files. It copies the compose files
// into a temporary project directory with synthetic env files, then renders
// them with `docker compose config --format json`. Nothing is started, built,
// pulled or stopped; DOCKER_HOST points at a closed port so a render that
// tried to reach a daemon would fail instead of touching the real one. The
// child environment is built from scratch, so no real variable, secret or env
// file is read, and rendered output is never printed.
//
//   node rust/stage4/transition/check-compose.mjs
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { PAID_KEYS, PINNED_ENV, RECORD_CA_PLACEHOLDER } from "../../stage0/record-env.mjs";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");

export const CA_TARGET = "/run/nexus/cookbook-ca.pem";
export const BASE = "docker-compose.yml";
export const RECORD = "docker-compose.record.yml";
export const TLS = "docker-compose.record-cookbook-tls.yml";
export const LEGACY_PROFILE = "legacy-gateway";
const COMPOSE_FILES = [BASE, RECORD, TLS];
const ENV_FILES = [
  "backend/gateway/.env",
  "backend/services/auth/.env",
  "backend/services/chat/.env",
  "backend/services/agent/.env",
  "backend/services/cookbook/.env",
];

// Synthetic values only, so Compose can interpolate. They are redacted from any
// error text; rendered output is never printed.
const DUMMY = {
  NEXUS_SERVICE_KEY: "dummy-service-key-for-config-check",
  REDIS_PASSWORD: "dummy-redis-password-for-config-check",
  MONGO_URI_RECORD: "mongodb://dummy:dummy@127.0.0.1:1/nexus_rust_record",
};
const PAID_SENTINEL = "dummy-paid-key-sentinel";
const DEAD_DOCKER_HOST = "tcp://127.0.0.1:1";
const RECORD_PORTS = new Set(["16379", "18006", "18100", "18101", "18102", "18103", "18104"]);
const REAL_PORTS = new Set(["6379", "8001", "8002", "8003", "8004", "8005", "8100", "11434"]);

export function dockerAvailable() {
  const probe = spawnSync("docker", ["compose", "version"], { stdio: "ignore", timeout: 20_000 });
  return probe.status === 0;
}

export function createProject() {
  const dir = mkdtempSync(join(tmpdir(), "nexus-compose-check-"));
  for (const file of COMPOSE_FILES) copyFileSync(join(REPO, file), join(dir, file));
  for (const file of ENV_FILES) {
    mkdirSync(dirname(join(dir, file)), { recursive: true });
    writeFileSync(join(dir, file), "");
  }
  const caFile = join(dir, "ca", "cookbook-ca.pem").replace(/\\/g, "/");
  mkdirSync(dirname(caFile), { recursive: true });
  writeFileSync(caFile, "synthetic placeholder, not a certificate\n");
  return {
    dir,
    caFile,
    cleanup: () => rmSync(dir, { recursive: true, force: true }),
  };
}

// Only `docker compose ... config`, only over the repository compose files,
// the one profile and the known service names.
const KNOWN_SERVICES = new Set(["redis", "chromadb", "agent", "cookbook"]);
export function composeArgs(project, { files, profiles = [], services = [] }) {
  for (const file of files) if (!COMPOSE_FILES.includes(file)) throw new Error(`check-compose does not render ${file}`);
  for (const profile of profiles) if (profile !== LEGACY_PROFILE) throw new Error(`check-compose does not use profile ${profile}`);
  for (const service of services) if (!KNOWN_SERVICES.has(service)) throw new Error(`check-compose does not select ${service}`);
  const args = ["compose", "--project-directory", project.dir];
  for (const profile of profiles) args.push("--profile", profile);
  for (const file of files) args.push("-f", join(project.dir, file));
  args.push("config", "--format", "json", ...services);
  return args;
}

const PASS_THROUGH = ["PATH", "Path", "PATHEXT", "SystemRoot", "windir", "ComSpec", "TEMP", "TMP", "USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA"];

export function childEnv(project, { record = false, caFile, caSha256, withCa = true } = {}) {
  const env = {};
  for (const key of PASS_THROUGH) if (process.env[key] !== undefined) env[key] = process.env[key];
  env.DOCKER_HOST = DEAD_DOCKER_HOST;
  env.NEXUS_SERVICE_KEY = DUMMY.NEXUS_SERVICE_KEY;
  env.REDIS_PASSWORD = DUMMY.REDIS_PASSWORD;
  if (withCa) env.NEXUS_COOKBOOK_CA_FILE = caFile ?? project.caFile;
  if (caSha256 !== undefined) env.NEXUS_COOKBOOK_CA_SHA256 = caSha256;
  if (record) {
    env.NEXUS_ENV_ROOT = project.dir.replace(/\\/g, "/");
    env.MONGO_URI_RECORD = DUMMY.MONGO_URI_RECORD;
    Object.assign(env, PINNED_ENV);
    // Inherited paid keys must not survive: the record overlay blanks them.
    for (const key of PAID_KEYS) env[key] = PAID_SENTINEL;
  }
  return env;
}

function redact(text) {
  let out = String(text);
  for (const value of [...Object.values(DUMMY), PAID_SENTINEL]) out = out.split(value).join("<redacted>");
  return out;
}

export function runCompose(project, options, envOptions) {
  const args = composeArgs(project, options);
  const result = spawnSync("docker", args, {
    cwd: project.dir,
    env: childEnv(project, envOptions),
    encoding: "utf8",
    timeout: 60_000,
    maxBuffer: 16 * 1024 * 1024,
  });
  return { status: result.status, stdout: result.stdout ?? "", stderr: redact(result.stderr ?? "") };
}

export function renderConfig(project, options, envOptions) {
  const result = runCompose(project, options, envOptions);
  if (result.status !== 0) throw new Error(`docker compose config failed (${result.status}): ${result.stderr.trim().slice(-600)}`);
  return JSON.parse(result.stdout);
}

const norm = (value) => {
  const text = String(value).replace(/\\/g, "/");
  return process.platform === "win32" ? text.toLowerCase() : text;
};
const names = (config) => Object.keys(config.services ?? {}).sort();
const ports = (service) => (service?.ports ?? []).map((p) => `${p.host_ip ?? ""}:${p.published}->${p.target}`);
const volumes = (service) => service?.volumes ?? [];
const env = (service) => service?.environment ?? {};

// Each helper returns problem strings naming the rule, never a rendered value.
function sameSet(actual, expected, label) {
  return JSON.stringify(actual) === JSON.stringify([...expected].sort()) ? [] : [`${label}: expected [${[...expected].sort()}], got [${actual}]`];
}

function caMount(config, caFile, label) {
  const problems = [];
  const mounts = volumes(config.services?.agent);
  if (mounts.length !== 1) return [`${label}: agent must have exactly one volume (the CA), found ${mounts.length}`];
  const [mount] = mounts;
  if (mount.type !== "bind") problems.push(`${label}: CA mount is not a bind mount`);
  if (mount.target !== CA_TARGET) problems.push(`${label}: CA mount target is not ${CA_TARGET}`);
  if (mount.read_only !== true) problems.push(`${label}: CA mount is not read-only`);
  if (norm(mount.source) !== norm(caFile)) problems.push(`${label}: CA mount source is not the generated certificate`);
  if (env(config.services.agent).NODE_EXTRA_CA_CERTS !== CA_TARGET) problems.push(`${label}: NODE_EXTRA_CA_CERTS is not ${CA_TARGET}`);
  return problems;
}

function noCa(config, label) {
  const problems = [];
  const agent = config.services?.agent;
  if (volumes(agent).length !== 0) problems.push(`${label}: agent still has volumes (CA mount not cleared)`);
  if (env(agent).NODE_EXTRA_CA_CERTS) problems.push(`${label}: NODE_EXTRA_CA_CERTS is not cleared`);
  if (JSON.stringify(config).includes("record-env.mjs")) problems.push(`${label}: the placeholder CA path reached the rendered config`);
  return problems;
}

// The legacy Node gateway publishes 8005 on every interface by design (it is
// the public entry point); the record overlay moves it to loopback.
function loopbackOnly(config, label, except = []) {
  const bad = [];
  for (const [name, service] of Object.entries(config.services ?? {})) {
    if (except.includes(name)) continue;
    for (const p of service.ports ?? []) if (p.host_ip !== "127.0.0.1") bad.push(name);
  }
  return bad.length ? [`${label}: published ports not on 127.0.0.1 for ${[...new Set(bad)]}`] : [];
}

function recordIsolation(config, label) {
  const problems = [];
  const text = JSON.stringify(config);
  for (const [name, service] of Object.entries(config.services ?? {})) {
    for (const p of service.ports ?? []) {
      if (REAL_PORTS.has(String(p.published))) problems.push(`${label}: ${name} publishes real port ${p.published}`);
      else if (!RECORD_PORTS.has(String(p.published))) problems.push(`${label}: ${name} publishes unexpected port ${p.published}`);
    }
    for (const mount of service.volumes ?? []) {
      if (norm(mount.source ?? "").includes("/.ollama")) problems.push(`${label}: ${name} mounts the real Ollama store`);
    }
    for (const value of Object.values(env(service))) {
      if (String(value).includes(":11434")) problems.push(`${label}: ${name} points at the real Ollama port`);
    }
  }
  for (const name of ["agent", "cookbook"]) {
    const service = config.services?.[name];
    if (!service) continue;
    for (const key of PAID_KEYS) if (env(service)[key] !== "") problems.push(`${label}: ${name} ${key} is not blank`);
  }
  if (text.includes(PAID_SENTINEL)) problems.push(`${label}: a paid-key value reached the rendered config`);
  const cookbook = config.services?.cookbook;
  if (cookbook) {
    if (cookbook.deploy) problems.push(`${label}: cookbook keeps the GPU reservation`);
    if (!volumes(cookbook).some((m) => m.target === "/ollama-models" && norm(m.source).endsWith("rust/stage0/empty-ollama"))) {
      problems.push(`${label}: cookbook does not mount the empty Ollama directory`);
    }
    if (env(cookbook).OLLAMA_URL !== "http://host.docker.internal:18434") problems.push(`${label}: cookbook OLLAMA_URL is not the model stub`);
  }
  if (env(config.services?.agent).LOCAL_LLM_URL !== "http://host.docker.internal:18434/v1") problems.push(`${label}: agent LOCAL_LLM_URL is not the model stub`);
  return problems;
}

export function evaluateBaseDefault(config, caFile) {
  const label = "base default";
  const problems = [
    ...sameSet(names(config), ["agent", "chromadb", "redis"], `${label} services`),
    ...caMount(config, caFile, label),
    ...loopbackOnly(config, label),
  ];
  if (env(config.services.agent).COOKBOOK_SERVICE_URL !== "https://host.docker.internal:8006") problems.push(`${label}: agent COOKBOOK_SERVICE_URL is not the 8006 HTTPS URL`);
  if (config.services.agent.depends_on?.cookbook) problems.push(`${label}: agent depends on the Cookbook container`);
  return problems;
}

export function evaluateLegacyProfile(config, caFile) {
  const label = "legacy profile";
  const problems = [
    ...sameSet(names(config), ["agent", "auth", "chat", "chromadb", "cookbook", "gateway", "redis"], `${label} services`),
    ...loopbackOnly(config, label, ["gateway"]),
  ];
  if (env(config.services.agent).COOKBOOK_SERVICE_URL !== "https://host.docker.internal:8006") problems.push(`${label}: agent COOKBOOK_SERVICE_URL is not the 8006 HTTPS URL`);
  if (env(config.services.gateway).COOKBOOK_SERVICE_URL !== "http://cookbook:8004") problems.push(`${label}: legacy gateway no longer reaches cookbook:8004`);
  if (!config.services.gateway.depends_on?.cookbook) problems.push(`${label}: legacy gateway does not depend on cookbook`);
  if (!(config.services.cookbook.profiles ?? []).includes(LEGACY_PROFILE)) problems.push(`${label}: cookbook is not under the ${LEGACY_PROFILE} profile`);
  problems.push(...caMount(config, caFile, label));
  return problems;
}

export function evaluateRecordLegacy(config) {
  const label = "base+record, legacy profile";
  const problems = [
    ...sameSet(names(config), ["agent", "auth", "chat", "chromadb", "cookbook", "gateway", "redis"], `${label} services`),
    ...noCa(config, label),
    ...recordIsolation(config, label),
    ...loopbackOnly(config, label),
  ];
  if (env(config.services.agent).COOKBOOK_SERVICE_URL !== "http://cookbook:8004") problems.push(`${label}: agent does not use http://cookbook:8004`);
  return problems;
}

export function evaluateRecordStage3List(config) {
  const label = "base+record, Stage 3 service list";
  const problems = [...noCa(config, label), ...recordIsolation(config, label)];
  for (const name of ["redis", "chromadb", "agent", "cookbook"]) if (!config.services?.[name]) problems.push(`${label}: ${name} is not selectable`);
  if (env(config.services?.agent).COOKBOOK_SERVICE_URL !== "http://cookbook:8004") problems.push(`${label}: agent does not use http://cookbook:8004`);
  if (!ports(config.services?.cookbook).includes("127.0.0.1:18104->8004")) problems.push(`${label}: cookbook is not on 18104`);
  return problems;
}

export function evaluateRecordTls(config, caFile) {
  const label = "base+record+TLS, Stage 4 service list";
  const problems = [
    ...sameSet(names(config), ["agent", "chromadb", "redis"], `${label} services`),
    ...caMount(config, caFile, label),
    ...recordIsolation(config, label),
    ...loopbackOnly(config, label),
  ];
  if (env(config.services.agent).COOKBOOK_SERVICE_URL !== "https://host.docker.internal:18106") problems.push(`${label}: agent does not use https://host.docker.internal:18106`);
  if (JSON.stringify(config).includes("record-env.mjs")) problems.push(`${label}: the placeholder CA path reached the rendered config`);
  if (!ports(config.services.agent).includes("127.0.0.1:18103->8003")) problems.push(`${label}: agent is not on 18103`);
  return problems;
}

export const STAGE3_SERVICES = ["redis", "chromadb", "agent", "cookbook"];
export const STAGE4_SERVICES = ["redis", "chromadb", "agent"];

// Renders every shape and returns the list of problems (empty when all hold).
export function checkCompose() {
  const project = createProject();
  const problems = [];
  const record = { record: true, caFile: RECORD_CA_PLACEHOLDER };
  try {
    const render = (label, options, envOptions, evaluate) => {
      try {
        problems.push(...evaluate(renderConfig(project, options, envOptions)));
      } catch (error) {
        problems.push(`${label}: ${error.message}`);
      }
    };
    render("base default", { files: [BASE] }, {}, (c) => evaluateBaseDefault(c, project.caFile));
    render("legacy profile", { files: [BASE], profiles: [LEGACY_PROFILE] }, {}, (c) => evaluateLegacyProfile(c, project.caFile));
    render("base+record legacy", { files: [BASE, RECORD], profiles: [LEGACY_PROFILE] }, record, evaluateRecordLegacy);
    render("base+record Stage 3", { files: [BASE, RECORD], services: STAGE3_SERVICES }, record, evaluateRecordStage3List);
    render("base+record+TLS", { files: [BASE, RECORD, TLS], services: STAGE4_SERVICES }, { record: true }, (c) => evaluateRecordTls(c, project.caFile));

    const missing = runCompose(project, { files: [BASE] }, { withCa: false });
    if (missing.status === 0) problems.push("base default without NEXUS_COOKBOOK_CA_FILE: Compose accepted a missing CA file");
    else if (!/NEXUS_COOKBOOK_CA_FILE|Nexus app first/.test(missing.stderr)) problems.push("base default without NEXUS_COOKBOOK_CA_FILE: the error does not name the variable");

    // Interpolation precedes merging, so the record files fail without the
    // placeholder even though the record overlay clears the mount.
    const bare = runCompose(project, { files: [BASE, RECORD], profiles: [LEGACY_PROFILE] }, { record: true, withCa: false });
    if (bare.status === 0) problems.push("base+record without NEXUS_COOKBOOK_CA_FILE: Compose accepted a missing CA variable");
  } finally {
    project.cleanup();
  }
  return problems;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (!dockerAvailable()) {
    process.stderr.write("[check-compose] docker CLI not found; nothing checked\n");
    process.exit(2);
  }
  const problems = checkCompose();
  for (const problem of problems) process.stderr.write(`[check-compose] ${problem}\n`);
  process.stderr.write(problems.length ? `[check-compose] ${problems.length} problem(s)\n` : "[check-compose] all shapes render as expected\n");
  process.exit(problems.length ? 1 : 0);
}
