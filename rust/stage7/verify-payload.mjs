// Checks on an extracted installer payload: drift from the inventory, secrets,
// and the import tables of the images that will run.
import { createHash } from "node:crypto";
import { lstatSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const ordinal = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

// Relative paths of every file, without following links.
export function listFiles(root) {
  const files = [];
  const visit = (directory, prefix) => {
    for (const name of readdirSync(directory)) {
      const path = join(directory, name);
      const rel = prefix ? `${prefix}/${name}` : name;
      const stat = lstatSync(path);
      if (stat.isSymbolicLink()) throw new Error(`Refusing link: ${rel}`);
      if (stat.isDirectory()) visit(path, rel);
      else if (stat.isFile()) files.push(rel);
      else throw new Error(`Refusing special file: ${rel}`);
    }
  };
  visit(root, "");
  return files.sort(ordinal);
}

export const sha256 = (content) => createHash("sha256").update(content).digest("hex");

export function verifyPayload(extractedDir, inventory) {
  const present = new Set(listFiles(extractedDir));
  const missing = [];
  const changed = [];
  for (const { path, size, sha256: expected } of inventory.files) {
    if (!present.delete(path)) {
      missing.push(path);
      continue;
    }
    const content = readFileSync(join(extractedDir, path));
    if (content.length !== size || sha256(content) !== expected) changed.push(path);
  }
  return { missing: missing.sort(ordinal), unexpected: [...present], changed: changed.sort(ordinal) };
}

const CREDENTIAL_FILES = [
  /^\.env(?!\.example$)/i,
  /\.env$/i,
  /^\.npmrc$/i,
  /\.(?:pem|key|p12|pfx|jks|keystore|kdbx)$/i,
  /^[._]netrc$/i,
  /^\.git-credentials$/i,
  /(?:service[-_]?account|firebase-adminsdk).*\.json$/i,
  /^(?:application_default_)?credentials(?:\.json)?$/i,
  /^client_secret.*\.json$/i,
  /^id_(?:rsa|dsa|ecdsa|ed25519)$/i,
];

// A header alone is what PEM parsers carry; a key needs a body as well.
const CONTENT_RULES = [
  [
    "private-key",
    /-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----(?:\\r|\\n|\s)+(?:[A-Za-z-]+: [^\r\n\\]*(?:\\r|\\n|\s)+)*[A-Za-z0-9+/]{40,}/,
  ],
  [
    "atlas-credential",
    /mongodb(?:\+srv)?:\/\/[^\s"'<>`:@/{}$]+:[^\s"'<>`@/{}$]+@[a-z0-9-]+\.[a-z0-9]+\.mongodb\.net/i,
  ],
  [
    "provider-token",
    /(?<![A-Za-z0-9])(?!AKIAIOSFODNN7EXAMPLE)(?:AKIA[0-9A-Z]{16}|ghp_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{60,}|sk-ant-[A-Za-z0-9_-]{40,}|sk-proj-[A-Za-z0-9_-]{40,}|gsk_[A-Za-z0-9]{48,}|sk-or-v1-[A-Za-z0-9]{40,}|hf_[A-Za-z0-9]{30,}|tvly-(?:(?:dev|prod)-)?[A-Za-z0-9]{32,})(?![A-Za-z0-9])/,
  ],
];
const GOOGLE_KEY = /(?<![A-Za-z0-9_-])AIza[0-9A-Za-z_-]{35}(?![A-Za-z0-9_-])/g;

// Returns which rule matched in which file, never the matched text. `allowed`
// holds the public Firebase web values that belong in the frontend.
export function scanSecrets(dir, knownValues = [], { allowed = [] } = {}) {
  const needles = knownValues.flatMap((value) => {
    if (!value) throw new Error("An empty value cannot be scanned for");
    return [Buffer.from(value, "utf8"), Buffer.from(value, "utf16le")];
  });
  const findings = [];
  for (const file of listFiles(dir)) {
    const content = readFileSync(join(dir, file));
    const text = content.toString("latin1");
    const name = file.split("/").at(-1);
    const report = (rule) => findings.push({ file, rule });
    if (CREDENTIAL_FILES.some((pattern) => pattern.test(name))) report("credential-file");
    if (needles.some((needle) => content.includes(needle))) report("known-value");
    for (const [rule, pattern] of CONTENT_RULES) if (pattern.test(text)) report(rule);
    if ((text.match(GOOGLE_KEY) ?? []).some((key) => !allowed.includes(key))) report("google-api-key");
    if (/\.json$/i.test(name) && /"type"\s*:\s*"service_account"/.test(text) && text.includes('"private_key"')) {
      report("service-account");
    }
  }
  return findings;
}

// Reads the machine type and the imported DLL names of a PE image, including
// delay-loaded ones. Returns null for anything that is not a PE image.
export function peImage(content) {
  if (content.length < 0x40 || content.toString("latin1", 0, 2) !== "MZ") return null;
  const header = content.readUInt32LE(0x3c);
  if (header + 24 > content.length || content.toString("latin1", header, header + 4) !== "PE\0\0") return null;
  const machine = content.readUInt16LE(header + 4);
  const sectionCount = content.readUInt16LE(header + 6);
  const optional = header + 24;
  const optionalSize = content.readUInt16LE(header + 20);
  const wide = content.readUInt16LE(optional) === 0x20b;
  const directories = optional + (wide ? 112 : 96);
  const directoryCount = content.readUInt32LE(directories - 4);
  const sections = Array.from({ length: sectionCount }, (_, index) => {
    const base = optional + optionalSize + index * 40;
    return {
      size: Math.max(content.readUInt32LE(base + 8), content.readUInt32LE(base + 16)),
      address: content.readUInt32LE(base + 12),
      offset: content.readUInt32LE(base + 20),
    };
  });
  const offsetOf = (address) => {
    const section = sections.find((s) => address >= s.address && address < s.address + s.size);
    if (!section) throw new Error("PE import table points outside its sections");
    return address - section.address + section.offset;
  };
  const stringAt = (address) => {
    const start = offsetOf(address);
    return content.toString("latin1", start, content.indexOf(0, start)).toLowerCase();
  };
  const imports = [];
  const readTable = (index, size, nameAt) => {
    if (index >= directoryCount) return;
    const address = content.readUInt32LE(directories + index * 8);
    if (!address) return;
    for (let entry = offsetOf(address); ; entry += size) {
      const name = content.readUInt32LE(entry + nameAt);
      if (!name) break;
      imports.push(stringAt(name));
    }
  };
  readTable(1, 20, 12);
  readTable(13, 32, 4);
  return { machine, wide, imports };
}

const DYNAMIC_CRT = /^(?:vcruntime140.*|msvcp140.*)\.dll$/;

// Only the approved files may be PE images, whatever their extension says, and
// none of them may need the Visual C++ redistributable.
export function checkImages(dir, approved) {
  const expected = new Set(approved);
  const images = [];
  const problems = [];
  for (const file of listFiles(dir)) {
    const image = peImage(readFileSync(join(dir, file)));
    if (expected.delete(file)) {
      if (!image || !image.wide || image.machine !== 0x8664) {
        problems.push({ file, rule: "not-a-pe64-image" });
        continue;
      }
      images.push({ file, imports: image.imports });
      if (image.imports.some((name) => DYNAMIC_CRT.test(name))) problems.push({ file, rule: "dynamic-crt" });
    } else if (image || /\.(?:exe|dll|node|sys|com|scr)$/i.test(file)) {
      problems.push({ file, rule: "unapproved-image" });
    }
  }
  for (const file of expected) problems.push({ file, rule: "missing-image" });
  problems.sort((a, b) => ordinal(a.file, b.file));
  return { images, problems };
}
