// Turns rust/stage5/inputs-extra.jsonl (the committed Stage 5 template, with
// __TOKEN_*__ placeholders) into built recorded-case inputs, the way
// rust/stage4/build-extra.mjs does, and writes the one generated body_file the
// template names: a multipart upload of a PDF long enough to need several
// 1000-character chunks (Stage 0's upload.pdf holds a single chunk). Both
// outputs are gitignored; the template is what is reviewed.
//
// The token work lives in `renderLines` and the fixture in
// `buildUploadMultipart`; tests exercise both without a JWT secret. The secret
// is read only when the script runs as the entry point.
//
// Usage (from the repo root):
//   node rust/stage5/build-extra.mjs [template] [output]
import { readFileSync, writeFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { isMainScript } from "../stage3/is-main.mjs";
import { fixedSessions, fixedToken, loadJwt, testRoot } from "../stage0/sessions.mjs";
import { readEnvValue } from "../../frontend/scripts/test-session.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const BOUNDARY = "RAFormBoundary0123";
export const UPLOAD_FILE = "stage5-upload-chunks.multipart";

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

// One-page PDF with 40 text lines of about 75 characters (about 3000
// characters in all, so three or four chunks). Written by hand, no
// dependencies, same bytes on every run.
function buildPdf() {
  const lines = Array.from({ length: 40 }, (_, i) =>
    `Stage 5 chunk sample line ${String(i + 1).padStart(2, "0")} ${"lorem ipsum dolor sit amet ".repeat(3)}`.slice(0, 75),
  );
  const content = `BT /F1 8 Tf 10 TL 36 760 Td\n${lines.map((line) => `(${line}) Tj T*`).join("\n")}\nET`;
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${Buffer.byteLength(content)} >>\nstream\n${content}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  let pdf = "%PDF-1.4\n";
  const offsets = [];
  objects.forEach((object, i) => {
    offsets.push(Buffer.byteLength(pdf));
    pdf += `${i + 1} 0 obj\n${object}\nendobj\n`;
  });
  const xref = Buffer.byteLength(pdf);
  pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const offset of offsets) pdf += `${String(offset).padStart(10, "0")} 00000 n \n`;
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return Buffer.from(pdf, "latin1");
}

// Multipart body shaped like rust/stage0/upload-pdf.multipart: field "file",
// the Stage 0 boundary, CRLF line ends.
export function buildUploadMultipart() {
  return Buffer.concat([
    Buffer.from(`--${BOUNDARY}\r\n`),
    Buffer.from('Content-Disposition: form-data; name="file"; filename="stage5-chunks.pdf"\r\n'),
    Buffer.from("Content-Type: application/pdf\r\n\r\n"),
    buildPdf(),
    Buffer.from(`\r\n--${BOUNDARY}--\r\n`),
  ]);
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
  };

  const out = renderLines(readFileSync(template, "utf8"), tokens);
  writeFileSync(output, out.join("\n") + "\n");
  // The recorder resolves body_file relative to the inputs file.
  writeFileSync(resolve(dirname(output), UPLOAD_FILE), buildUploadMultipart());
  console.log(`wrote ${out.length} cases to ${output}`);
}

if (isMainScript(import.meta.url)) await main();
