// Turns inputs.template.jsonl into inputs.jsonl by replacing the token
// placeholders with the fixed recording tokens. Never prints the secret or a
// full token.
//
// Usage (from the repo root):
//   node rust/stage0/build-inputs.mjs [template] [output]
import { readFileSync, writeFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { fixedSessions, fixedToken, noSidToken, loadJwt, testRoot } from "./sessions.mjs";
import { readEnvValue } from "../../frontend/scripts/test-session.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const template = resolve(process.argv[2] || resolve(here, "inputs.template.jsonl"));
const output = resolve(process.argv[3] || resolve(here, "inputs.jsonl"));

const secret = readEnvValue(resolve(testRoot(), "backend", "services", "auth", ".env"), "JWT_SECRET");
if (!secret) throw new Error("JWT_SECRET is empty in the auth .env");

const jwt = loadJwt();
const s = fixedSessions();
const tokens = {
  __TOKEN_A__: fixedToken({ ...s.a, secret }, jwt),
  __TOKEN_B__: fixedToken({ ...s.b, secret }, jwt),
  __TOKEN_LOGOUT__: fixedToken({ ...s.logout, secret }, jwt),
  __TOKEN_NOSID__: noSidToken(secret, jwt),
};

const lines = readFileSync(template, "utf8").split(/\r?\n/).filter((l) => l.trim());
const out = lines.map((line, i) => {
  let text = line;
  for (const [placeholder, token] of Object.entries(tokens)) text = text.split(placeholder).join(token);
  if (/__TOKEN_[A-Z]+__/.test(text)) throw new Error(`line ${i + 1}: unknown token placeholder`);
  JSON.parse(text);
  return text;
});
writeFileSync(output, out.join("\n") + "\n");

const used = Object.keys(tokens).map((k) => `${k}=${tokens[k].slice(0, 8)}…`).join(" ");
console.log(`wrote ${out.length} cases to ${output} (${used})`);
