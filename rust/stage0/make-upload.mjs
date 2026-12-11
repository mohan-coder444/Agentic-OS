// Builds the upload fixtures for recording:
//   rust/stage0/upload.pdf            one page, text "Stage 0 recording sample"
//   rust/stage0/upload-pdf.multipart  accepted case (application/pdf part)
//   rust/stage0/upload-txt.multipart  rejected case (text/plain part)
// Both bodies use field name "file", boundary RAFormBoundary0123 and CRLF.
//
// Usage (from the repo root): node rust/stage0/make-upload.mjs
import { existsSync, writeFileSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createRequire } from "node:module";

const repo = process.env.NEXUS_REPO || process.cwd();
const root = process.env.NEXUS_TEST_ROOT || "D:/MY PROJECTS/CLG projects/Multi Agentic platform/1.cortexAI";
const out = resolve(repo, "rust", "stage0");
const BOUNDARY = "RAFormBoundary0123";

function loadPdfLib() {
  const require = createRequire(import.meta.url);
  for (const base of [repo, root]) {
    const dir = resolve(base, "frontend", "node_modules", "pdf-lib");
    if (existsSync(dir)) return require(dir);
  }
  throw new Error("pdf-lib not found; run npm ci in frontend");
}

async function makePdf() {
  const { PDFDocument, StandardFonts } = loadPdfLib();
  // Fixed dates and metadata so the bytes are the same on every run.
  const fixed = new Date("2026-12-11T00:00:00Z");
  const doc = await PDFDocument.create({ updateMetadata: false });
  doc.setCreationDate(fixed);
  doc.setModificationDate(fixed);
  doc.setProducer("nexus stage0");
  doc.setCreator("nexus stage0");
  const font = await doc.embedFont(StandardFonts.Helvetica);
  const page = doc.addPage([612, 792]);
  page.drawText("Stage 0 recording sample", { x: 72, y: 700, size: 18, font });
  // No object streams: keeps the text stream simple for pdf-parse.
  return Buffer.from(await doc.save({ useObjectStreams: false }));
}

function multipart(filename, type, bytes) {
  if (bytes.includes(Buffer.from(BOUNDARY))) throw new Error(`${filename} contains the boundary`);
  return Buffer.concat([
    Buffer.from(`--${BOUNDARY}\r\n`),
    Buffer.from(`Content-Disposition: form-data; name="file"; filename="${filename}"\r\n`),
    Buffer.from(`Content-Type: ${type}\r\n`),
    Buffer.from("\r\n"),
    bytes,
    Buffer.from(`\r\n--${BOUNDARY}--\r\n`),
  ]);
}

const pdfPath = resolve(out, "upload.pdf");
// Reuse a committed PDF so the multipart body matches it byte for byte.
const pdf = existsSync(pdfPath) && process.argv[2] !== "--fresh" ? readFileSync(pdfPath) : await makePdf();
if (!existsSync(pdfPath) || process.argv[2] === "--fresh") writeFileSync(pdfPath, pdf);

const txt = Buffer.from("Stage 0 recording sample\n");
writeFileSync(resolve(out, "upload-pdf.multipart"), multipart("upload.pdf", "application/pdf", pdf));
writeFileSync(resolve(out, "upload-txt.multipart"), multipart("upload.txt", "text/plain", txt));
console.log(`upload.pdf ${pdf.length} bytes; multipart bodies written to ${out}`);
