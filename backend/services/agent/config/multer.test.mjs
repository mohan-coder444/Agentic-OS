import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

test("upload_dir_from_env_is_created", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "nexus-agent-upload-test-"));
  const uploadDir = path.join(root, "nested", "uploads");
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));

  const previous = process.env.AGENT_UPLOAD_DIR;
  process.env.AGENT_UPLOAD_DIR = uploadDir;
  t.after(() => {
    if (previous === undefined) delete process.env.AGENT_UPLOAD_DIR;
    else process.env.AGENT_UPLOAD_DIR = previous;
  });

  const moduleUrl = new URL(`./multer.js?test=${Date.now()}`, pathToFileURL(`${import.meta.dirname}/`));
  const { ensureUploadDir, getUploadDir } = await import(moduleUrl.href);
  const configuredUploadDir = await new Promise((resolve, reject) => {
    ensureUploadDir((error, directory) => error ? reject(error) : resolve(directory));
  });
  assert.equal(getUploadDir(), uploadDir);
  assert.equal(configuredUploadDir, uploadDir);
  assert.equal(fs.statSync(uploadDir).isDirectory(), true);
});

test("upload_dir_defaults_to_config_temp_when_unset", async (t) => {
  const previous = process.env.AGENT_UPLOAD_DIR;
  delete process.env.AGENT_UPLOAD_DIR;
  t.after(() => {
    if (previous === undefined) delete process.env.AGENT_UPLOAD_DIR;
    else process.env.AGENT_UPLOAD_DIR = previous;
  });

  const moduleUrl = new URL(`./multer.js?default-test=${Date.now()}`, pathToFileURL(`${import.meta.dirname}/`));
  const { getUploadDir } = await import(moduleUrl.href);
  assert.equal(getUploadDir(), path.join(import.meta.dirname, "temp"));
});

test("upload_dir_uses_environment_set_after_module_import", async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "nexus-agent-upload-late-env-test-"));
  const uploadDir = path.join(root, "late", "uploads");
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));

  const previous = process.env.AGENT_UPLOAD_DIR;
  delete process.env.AGENT_UPLOAD_DIR;
  t.after(() => {
    if (previous === undefined) delete process.env.AGENT_UPLOAD_DIR;
    else process.env.AGENT_UPLOAD_DIR = previous;
  });

  const moduleUrl = new URL(`./multer.js?late-test=${Date.now()}`, pathToFileURL(`${import.meta.dirname}/`));
  const { ensureUploadDir, getUploadDir } = await import(moduleUrl.href);
  process.env.AGENT_UPLOAD_DIR = ` ${uploadDir} `;

  const resolvedUploadDir = await new Promise((resolve, reject) => {
    ensureUploadDir((error, directory) => error ? reject(error) : resolve(directory));
  });
  assert.equal(resolvedUploadDir, uploadDir);
  assert.equal(fs.statSync(resolvedUploadDir).isDirectory(), true);
});

test("importing_multer_does_not_create_default_upload_directory", async (t) => {
  const previous = process.env.AGENT_UPLOAD_DIR;
  delete process.env.AGENT_UPLOAD_DIR;
  t.after(() => {
    if (previous === undefined) delete process.env.AGENT_UPLOAD_DIR;
    else process.env.AGENT_UPLOAD_DIR = previous;
  });

  const defaultDir = path.join(import.meta.dirname, "temp");
  const existedBefore = fs.existsSync(defaultDir);
  const moduleUrl = new URL(`./multer.js?no-eager-write=${Date.now()}`, pathToFileURL(`${import.meta.dirname}/`));
  const { getUploadDir } = await import(moduleUrl.href);
  assert.equal(getUploadDir(), defaultDir);
  assert.equal(fs.existsSync(defaultDir), existedBefore);
});
