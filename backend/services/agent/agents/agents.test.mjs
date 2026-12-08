import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));

// Every failure string that used to be returned as an answer. An agent that
// reintroduces one of these is lying to the user again.
const FORBIDDEN = [
  "Echo:",
  "(stub",
  "All providers unavailable",
  "No LLM available",
  "No answer for:",
  "No description returned",
  "Failed to analyze image:",
  "No image file provided",
  "Failed to generate image:",
  "PPT outline for:",
  "PPT data for:",
  "PDF content for:",
  "not code generation.",
];

test("no agent returns a failure string as an answer", () => {
  const offenders = [];
  for (const file of readdirSync(here).filter((f) => f.endsWith(".agent.js"))) {
    const source = readFileSync(join(here, file), "utf8");
    for (const needle of FORBIDDEN) {
      if (source.includes(needle)) offenders.push(`${file}: ${needle}`);
    }
  }
  assert.deepEqual(offenders, [], `agents still contain failure strings:\n${offenders.join("\n")}`);
});

test("every agent that can fail throws an AgentError", () => {
  const offenders = [];
  for (const file of readdirSync(here).filter((f) => f.endsWith(".agent.js"))) {
    const source = readFileSync(join(here, file), "utf8");
    const hasStub = FORBIDDEN.some((needle) => source.includes(needle));
    const throws = source.includes("new AgentError(");
    if (hasStub && !throws) offenders.push(file);
  }
  assert.deepEqual(offenders, []);
});
