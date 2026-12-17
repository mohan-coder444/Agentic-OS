// Turns inputs-extra.jsonl (the committed Stage 3 template, with __TOKEN_*__
// placeholders) into built recorded-case inputs, the way
// rust/stage0/build-inputs.mjs does for inputs.template.jsonl. Also writes the
// generated body_file payloads the oversized cases need, beside the built
// file (the recorder resolves body_file relative to the inputs file, as with
// Stage 0's upload-*.multipart). Built outputs are gitignored; never prints
// a token or secret.
//
// Usage (from the repo root):
//   node rust/stage3/build-extra.mjs [template] [output]
import { readFileSync, writeFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { fixedSessions, fixedToken, noSidToken, loadJwt, testRoot } from "../stage0/sessions.mjs";
import { readEnvValue } from "../../frontend/scripts/test-session.mjs";

const here = dirname(fileURLToPath(import.meta.url));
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

// Generated body_file payloads (deterministic; sizes are the point):
//  - auth oversized: JSON body of 65600 bytes, over the auth service's
//    64 KB (65536 byte) express.json limit.
//  - prompt too long: a 20001-unit prompt (chat limit 20000 code points),
//    well under the chat 5 MB parser limit so Zod is what refuses it.
//  - chat oversized: a 5 MiB prompt, over the chat service's 5 MB parser
//    limit (5242880 bytes) before Zod ever sees it.
const GENERATED_BODIES = {
  "stage3-auth-oversized.json": () => {
    const wrap = '{"idToken":""}';
    return `{"idToken":"${"x".repeat(65600 - wrap.length)}"}`;
  },
  "stage3-prompt-20001.json": () => JSON.stringify({ prompt: "x".repeat(20001) }),
  "stage3-chat-oversized.json": () => JSON.stringify({ prompt: "x".repeat(5242880) }),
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

const outDir = dirname(output);
for (const [name, gen] of Object.entries(GENERATED_BODIES)) {
  const needed = out.some((l) => l.includes(`"body_file":"${name}"`));
  if (needed) writeFileSync(resolve(outDir, name), gen());
}

const used = Object.keys(tokens).map((k) => `${k}=${tokens[k].slice(0, 8)}…`).join(" ");
console.log(`wrote ${out.length} cases to ${output} (${used})`);
