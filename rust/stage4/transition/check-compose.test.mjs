import test, { after } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readdirSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { PAID_KEYS, RECORD_CA_PLACEHOLDER } from "../../stage0/record-env.mjs";
import {
  BASE,
  CA_TARGET,
  LEGACY_PROFILE,
  RECORD,
  STAGE3_SERVICES,
  STAGE4_SERVICES,
  TLS,
  checkCompose,
  childEnv,
  composeArgs,
  createProject,
  dockerAvailable,
  evaluateBaseDefault,
  evaluateLegacyProfile,
  evaluateRecordLegacy,
  evaluateRecordStage3List,
  evaluateRecordTls,
  renderConfig,
} from "./check-compose.mjs";

const hasDocker = dockerAvailable();
const skip = hasDocker ? false : "docker CLI not available";

test("the project is a temporary directory with empty env files and a synthetic CA", (t) => {
  const project = createProject();
  t.after(project.cleanup);
  assert.ok(resolve(project.dir).startsWith(resolve(tmpdir())));
  for (const file of ["backend/gateway/.env", "backend/services/auth/.env", "backend/services/chat/.env", "backend/services/agent/.env", "backend/services/cookbook/.env"]) {
    assert.equal(statSync(`${project.dir}/${file}`).size, 0, file);
  }
  assert.ok(existsSync(project.caFile));
  assert.deepEqual(readdirSync(project.dir).filter((n) => n.endsWith(".yml")).sort(), [BASE, TLS, RECORD].sort());
  project.cleanup();
  assert.ok(!existsSync(project.dir));
});

test("only docker compose config is ever built, and only over known inputs", (t) => {
  const project = createProject();
  t.after(project.cleanup);
  const args = composeArgs(project, { files: [BASE, RECORD, TLS], profiles: [LEGACY_PROFILE], services: STAGE3_SERVICES });
  assert.equal(args[0], "compose");
  assert.equal(args.filter((a) => ["up", "down", "run", "exec", "pull", "build", "start", "stop", "rm", "ps", "logs", "cp"].includes(a)).length, 0);
  assert.deepEqual(args.slice(args.indexOf("config"), args.indexOf("config") + 3), ["config", "--format", "json"]);
  assert.throws(() => composeArgs(project, { files: ["../docker-compose.yml"] }), /does not render/);
  assert.throws(() => composeArgs(project, { files: [BASE], profiles: ["other"] }), /profile/);
  assert.throws(() => composeArgs(project, { files: [BASE], services: ["auth; up"] }), /does not select/);
});

test("the child environment is built from scratch, with a dead Docker host and only synthetic values", (t) => {
  const project = createProject();
  t.after(project.cleanup);
  const saved = { NEXUS_SERVICE_KEY: process.env.NEXUS_SERVICE_KEY, OPENROUTER_API_KEY: process.env.OPENROUTER_API_KEY, DOCKER_HOST: process.env.DOCKER_HOST, COMPOSE_PROFILES: process.env.COMPOSE_PROFILES };
  process.env.NEXUS_SERVICE_KEY = "real-looking-key";
  process.env.OPENROUTER_API_KEY = "real-looking-paid-key";
  process.env.DOCKER_HOST = "tcp://real-daemon:2375";
  process.env.COMPOSE_PROFILES = "legacy-gateway";
  t.after(() => {
    for (const [key, value] of Object.entries(saved)) value === undefined ? delete process.env[key] : (process.env[key] = value);
  });
  const env = childEnv(project, { record: true });
  assert.equal(env.DOCKER_HOST, "tcp://127.0.0.1:1");
  assert.notEqual(env.NEXUS_SERVICE_KEY, "real-looking-key");
  assert.match(env.NEXUS_SERVICE_KEY, /^dummy-/);
  assert.match(env.OPENROUTER_API_KEY, /^dummy-/);
  assert.equal(env.COMPOSE_PROFILES, undefined);
  assert.equal(env.MONGO_URI_RECORD.endsWith("/nexus_rust_record"), true);
  assert.ok(env.MONGO_URI_RECORD.includes("127.0.0.1"));
});

test("all Compose shapes render as the Stage 4 design requires", { skip }, () => {
  const problems = checkCompose();
  assert.deepEqual(problems, []);
});

test(
  "the agent-only CA fingerprint label renders from the synthetic child environment",
  { skip },
  (t) => {
    const project = createProject();
    t.after(project.cleanup);
    const fingerprint = "a".repeat(64);
    const config = renderConfig(
      project,
      { files: [BASE] },
      { caSha256: fingerprint },
    );
    assert.equal(
      config.services.agent.labels["com.nexus.cookbook-ca-sha256"],
      fingerprint,
    );
    assert.equal(config.services.redis.labels, undefined);
    assert.equal(config.services.chromadb.labels, undefined);
  },
);

// The evaluators must be able to fail: render one real shape, break it, and
// expect the named problem. Compose runs once per shape.
const rendered = {};
function shapes() {
  if (rendered.project) return rendered;
  const project = createProject();
  rendered.project = project;
  const record = { record: true, caFile: RECORD_CA_PLACEHOLDER };
  rendered.base = renderConfig(project, { files: [BASE] });
  rendered.legacy = renderConfig(project, { files: [BASE], profiles: [LEGACY_PROFILE] });
  rendered.recordLegacy = renderConfig(project, { files: [BASE, RECORD], profiles: [LEGACY_PROFILE] }, record);
  rendered.stage3 = renderConfig(project, { files: [BASE, RECORD], services: STAGE3_SERVICES }, record);
  rendered.tls = renderConfig(project, { files: [BASE, RECORD, TLS], services: STAGE4_SERVICES }, { record: true });
  return rendered;
}
after(() => rendered.project?.cleanup());
const clone = (value) => JSON.parse(JSON.stringify(value));

test("a good render of each shape has no problems", { skip }, () => {
  const s = shapes();
  assert.deepEqual(evaluateBaseDefault(s.base, s.project.caFile), []);
  assert.equal(s.base.services.agent.labels["com.nexus.cookbook-ca-sha256"], "");
  assert.deepEqual(evaluateLegacyProfile(s.legacy, s.project.caFile), []);
  assert.deepEqual(evaluateRecordLegacy(s.recordLegacy), []);
  assert.equal(s.recordLegacy.services.agent.labels["com.nexus.cookbook-ca-sha256"], "");
  assert.deepEqual(evaluateRecordStage3List(s.stage3), []);
  assert.deepEqual(evaluateRecordTls(s.tls, s.project.caFile), []);
});

test("production keeps its CA: the checks fail when the mount, target or read-only flag is lost", { skip }, () => {
  const s = shapes();
  let c = clone(s.base);
  c.services.agent.volumes = [];
  assert.match(evaluateBaseDefault(c, s.project.caFile).join("\n"), /exactly one volume/);
  c = clone(s.base);
  c.services.agent.volumes[0].read_only = false;
  assert.match(evaluateBaseDefault(c, s.project.caFile).join("\n"), /not read-only/);
  c = clone(s.base);
  c.services.agent.volumes[0].target = "/other.pem";
  assert.match(evaluateBaseDefault(c, s.project.caFile).join("\n"), /target is not/);
  c = clone(s.base);
  c.services.agent.environment.COOKBOOK_SERVICE_URL = "http://cookbook:8004";
  assert.match(evaluateBaseDefault(c, s.project.caFile).join("\n"), /8006 HTTPS/);
  c = clone(s.base);
  delete c.services.agent.environment.NODE_EXTRA_CA_CERTS;
  assert.match(evaluateBaseDefault(c, s.project.caFile).join("\n"), /NODE_EXTRA_CA_CERTS/);
});

test("the legacy record shape fails when a CA mount, HTTPS URL or the placeholder survives", { skip }, () => {
  const s = shapes();
  let c = clone(s.recordLegacy);
  c.services.agent.volumes = [{ type: "bind", source: RECORD_CA_PLACEHOLDER, target: CA_TARGET, read_only: true }];
  const text = evaluateRecordLegacy(c).join("\n");
  assert.match(text, /CA mount not cleared/);
  assert.match(text, /placeholder CA path reached/);
  c = clone(s.recordLegacy);
  c.services.agent.environment.NODE_EXTRA_CA_CERTS = CA_TARGET;
  assert.match(evaluateRecordLegacy(c).join("\n"), /not cleared/);
  c = clone(s.recordLegacy);
  c.services.agent.environment.COOKBOOK_SERVICE_URL = "https://host.docker.internal:8006";
  assert.match(evaluateRecordLegacy(c).join("\n"), /http:\/\/cookbook:8004/);
});

test("isolation checks catch real ports, the real Ollama, paid keys and the GPU reservation", { skip }, () => {
  const s = shapes();
  let c = clone(s.recordLegacy);
  c.services.agent.ports[0].published = "8003";
  assert.match(evaluateRecordLegacy(c).join("\n"), /real port 8003/);
  c = clone(s.recordLegacy);
  c.services.agent.environment.LOCAL_LLM_URL = "http://host.docker.internal:11434/v1";
  assert.match(evaluateRecordLegacy(c).join("\n"), /real Ollama port/);
  c = clone(s.recordLegacy);
  c.services.cookbook.volumes[0].source = "C:/Users/someone/.ollama/models";
  assert.match(evaluateRecordLegacy(c).join("\n"), /real Ollama store/);
  c = clone(s.recordLegacy);
  c.services.cookbook.environment[PAID_KEYS[1]] = "x";
  assert.match(evaluateRecordLegacy(c).join("\n"), /OPENROUTER_API_KEY is not blank/);
  c = clone(s.recordLegacy);
  c.services.cookbook.deploy = { resources: {} };
  assert.match(evaluateRecordLegacy(c).join("\n"), /GPU reservation/);
  c = clone(s.recordLegacy);
  c.services.gateway.ports[0].host_ip = "0.0.0.0";
  assert.match(evaluateRecordLegacy(c).join("\n"), /not on 127\.0\.0\.1/);
});

test("the TLS shape fails without the generated CA, on the wrong URL, or with a Cookbook container", { skip }, () => {
  const s = shapes();
  let c = clone(s.tls);
  c.services.agent.volumes = [];
  assert.match(evaluateRecordTls(c, s.project.caFile).join("\n"), /exactly one volume/);
  c = clone(s.tls);
  c.services.agent.volumes[0].source = RECORD_CA_PLACEHOLDER;
  assert.match(evaluateRecordTls(c, s.project.caFile).join("\n"), /not the generated certificate/);
  c = clone(s.tls);
  c.services.agent.environment.COOKBOOK_SERVICE_URL = "http://host.docker.internal:18106";
  assert.match(evaluateRecordTls(c, s.project.caFile).join("\n"), /18106/);
  c = clone(s.tls);
  c.services.cookbook = clone(s.stage3.services.cookbook);
  assert.match(evaluateRecordTls(c, s.project.caFile).join("\n"), /services/);
});

test("the Stage 3 explicit service list can still select the Python Cookbook", { skip }, () => {
  const s = shapes();
  assert.ok(s.stage3.services.cookbook);
  assert.deepEqual(s.stage3.services.cookbook.ports.map((p) => `${p.host_ip}:${p.published}->${p.target}`), ["127.0.0.1:18104->8004"]);
  assert.equal(s.base.services.cookbook, undefined, "the default selection no longer includes the Cookbook container");
});
