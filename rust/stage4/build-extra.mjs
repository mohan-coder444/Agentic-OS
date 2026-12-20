// Turns rust/stage4/inputs-extra.jsonl (the committed Stage 4 template, with
// __TOKEN_*__ placeholders) into built recorded-case inputs, the way
// rust/stage3/build-extra.mjs does for its extras. The built file is
// gitignored; the template is what is reviewed.
//
// All ten Stage 4 extras are plain cookbook calls: no generated body_file
// payloads, so unlike Stage 3 this builder only substitutes tokens. The token
// work lives in `renderLines`, which tests exercise with synthetic tokens; the
// JWT secret is read only when the script runs as the entry point.
//
// Usage (from the repo root):
//   node rust/stage4/build-extra.mjs [template] [output]
import { readFileSync, writeFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { isMainScript } from "../stage3/is-main.mjs";
import { fixedSessions, fixedToken, noSidToken, loadJwt, testRoot } from "../stage0/sessions.mjs";
import { readEnvValue } from "../../frontend/scripts/test-session.mjs";

const here = dirname(fileURLToPath(import.meta.url));

// Replaces every known placeholder, refuses a leftover `__TOKEN_*__` (a typo
// must not reach the recorder as a literal), and requires each line to be
// JSON. One output line per input case, in input order.
export function renderLines(templateText, tokens) {
  const lines = templateText.split(/\r?\n/).filter((line) => line.trim());
  return lines.map((line, index) => {
    let text = line;
    for (const [placeholder, token] of Object.entries(tokens)) {
      text = text.split(placeholder).join(token);
    }
    if (/__TOKEN_[A-Z]+__/.test(text)) {
      throw new Error(`line ${index + 1}: unknown token placeholder`);
    }
    JSON.parse(text);
    return text;
  });
}

async function main() {
  const template = resolve(process.argv[2] || resolve(here, "inputs-extra.jsonl"));
  const output = resolve(process.argv[3] || resolve(here, "inputs-extra.built.jsonl"));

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

  const out = renderLines(readFileSync(template, "utf8"), tokens);
  writeFileSync(output, out.join("\n") + "\n");
  console.log(`wrote ${out.length} cases to ${output}`);
}

if (isMainScript(import.meta.url)) await main();
