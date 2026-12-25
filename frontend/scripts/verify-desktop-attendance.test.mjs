import assert from "node:assert/strict";
import { existsSync, mkdtempSync, mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  closeSessionQuietly,
  createProofProfiles,
  resolveProofProfileRoot,
  seedProofSessions,
} from "./verify-desktop-attendance.mjs";

async function withTempDir(run) {
  const dir = mkdtempSync(join(tmpdir(), "nexus-attendance-test-"));
  try {
    await run(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

// A fake "real" %LOCALAPPDATA% that differs from the proof root.
function fakeRealProfile(dir) {
  const real = join(dir, "real-localappdata");
  mkdirSync(real);
  return real;
}

test("profile root: missing variable is a precise blocked reason", async () => {
  await withTempDir(async (dir) => {
    const result = resolveProofProfileRoot({}, fakeRealProfile(dir));
    assert.equal(result.ok, false);
    assert.match(result.detail, /NEXUS_PROOF_PROFILE_ROOT is not set/);
  });
});

test("profile root: relative path is refused", async () => {
  await withTempDir(async (dir) => {
    const result = resolveProofProfileRoot(
      { NEXUS_PROOF_PROFILE_ROOT: "relative/root" },
      fakeRealProfile(dir),
    );
    assert.equal(result.ok, false);
    assert.match(result.detail, /absolute/);
  });
});

test("profile root: nonexistent directory and plain file are refused", async () => {
  await withTempDir(async (dir) => {
    const real = fakeRealProfile(dir);
    const missing = resolveProofProfileRoot({ NEXUS_PROOF_PROFILE_ROOT: join(dir, "nope") }, real);
    assert.equal(missing.ok, false);
    assert.match(missing.detail, /existing directory/);

    const file = join(dir, "a-file");
    writeFileSync(file, "x");
    const notDir = resolveProofProfileRoot({ NEXUS_PROOF_PROFILE_ROOT: file }, real);
    assert.equal(notDir.ok, false);
    assert.match(notDir.detail, /existing directory/);
  });
});

test("profile root: inside, equal to, or containing the real LOCALAPPDATA is refused", async () => {
  await withTempDir(async (dir) => {
    const real = fakeRealProfile(dir);
    const inside = join(real, "Temp");
    mkdirSync(inside);
    for (const candidate of [real, inside, dir]) {
      const result = resolveProofProfileRoot({ NEXUS_PROOF_PROFILE_ROOT: candidate }, real);
      assert.equal(result.ok, false, candidate);
      assert.match(result.detail, /outside the real %LOCALAPPDATA%/);
    }
  });
});

test("profile root: a symlink is refused", async () => {
  await withTempDir(async (dir) => {
    const real = fakeRealProfile(dir);
    const target = join(dir, "target");
    const link = join(dir, "link");
    mkdirSync(target);
    try {
      symlinkSync(target, link, "junction");
    } catch {
      return;
    }
    const result = resolveProofProfileRoot({ NEXUS_PROOF_PROFILE_ROOT: link }, real);
    assert.equal(result.ok, false);
  });
});

test("profile root: a valid directory outside the real profile is accepted", async () => {
  await withTempDir(async (dir) => {
    const real = fakeRealProfile(dir);
    const root = join(dir, "proof-root");
    mkdirSync(root);
    const result = resolveProofProfileRoot({ NEXUS_PROOF_PROFILE_ROOT: root }, real);
    assert.equal(result.ok, true);
    assert.equal(result.root, root);
  });
});

test("profiles: created under the given root, distinct, and ready to seed", async () => {
  await withTempDir(async (dir) => {
    const root = join(dir, "proof-root");
    mkdirSync(root);
    const { profileA, profileB } = await createProofProfiles(root);
    assert.notEqual(profileA, profileB);
    assert.ok(profileA.startsWith(root) && profileB.startsWith(root));
    assert.ok(existsSync(profileA) && existsSync(profileB));
  });
});

test("profiles: without a root they fall back to tmpdir (Electron mode)", async () => {
  const { profileA, profileB } = await createProofProfiles(undefined);
  try {
    assert.ok(profileA.startsWith(tmpdir()) && profileB.startsWith(tmpdir()));
  } finally {
    rmSync(profileA, { recursive: true, force: true });
    rmSync(profileB, { recursive: true, force: true });
  }
});

function fakeSessions() {
  const calls = [];
  const closed = [];
  const createSession = async (options) => {
    calls.push(options);
    return { token: `t-${options.userId}`, close: () => closed.push(options.userId) };
  };
  return { calls, closed, createSession };
}

test("sessions in Tauri mode: each user is seeded into its own profile localappdata", async () => {
  await withTempDir(async (dir) => {
    const profileA = join(dir, "a");
    const profileB = join(dir, "b");
    mkdirSync(profileA);
    mkdirSync(profileB);
    const { calls, createSession } = fakeSessions();
    const result = await seedProofSessions({
      tauriMode: true,
      testRoot: "/test-root",
      profileA,
      profileB,
      ownerA: "owner-a",
      ownerB: "owner-b",
      createSession,
    });
    assert.equal(calls.length, 2);
    assert.equal(calls[0].localAppData, join(profileA, "localappdata"));
    assert.equal(calls[1].localAppData, join(profileB, "localappdata"));
    assert.equal(calls[0].userId, "owner-a");
    assert.equal(calls[1].userId, "owner-b");
    assert.equal(calls[0].root, "/test-root");
    for (const call of calls) assert.equal("legacyRedis" in call, false);
    assert.ok(existsSync(join(profileA, "localappdata")));
    assert.ok(existsSync(join(profileB, "localappdata")));
    assert.equal(result.sessionA.token, "t-owner-a");
    assert.equal(result.sessionB.token, "t-owner-b");
    assert.match(result.detail, /profile session files/);
    assert.doesNotMatch(result.detail, /Redis/);
  });
});

test("sessions in Electron mode: the Redis path is kept, no localAppData", async () => {
  const { calls, createSession } = fakeSessions();
  const result = await seedProofSessions({
    tauriMode: false,
    testRoot: "/test-root",
    profileA: "/unused-a",
    profileB: "/unused-b",
    ownerA: "owner-a",
    ownerB: "owner-b",
    createSession,
  });
  assert.equal(calls.length, 2);
  for (const call of calls) {
    assert.equal("localAppData" in call, false);
    assert.equal(call.legacyRedis, true);
  }
  assert.equal(result.detail, "two distinct users, stored in Redis");
});

test("sessions in Tauri mode: a failure creating B closes A and rethrows", async () => {
  await withTempDir(async (dir) => {
    const profileA = join(dir, "a");
    const profileB = join(dir, "b");
    mkdirSync(profileA);
    mkdirSync(profileB);
    const closed = [];
    const createSession = async (options) => {
      if (options.userId === "owner-b") throw new Error("boom");
      return { close: () => closed.push(options.userId) };
    };
    await assert.rejects(
      seedProofSessions({
        tauriMode: true,
        testRoot: "/test-root",
        profileA,
        profileB,
        ownerA: "owner-a",
        ownerB: "owner-b",
        createSession,
      }),
      /boom/,
    );
    assert.deepEqual(closed, ["owner-a"]);
  });
});

test("closeSessionQuietly: tolerates a missing session", async () => {
  await closeSessionQuietly(null);
  await closeSessionQuietly(undefined);
});

test("closeSessionQuietly: a sync close with no return value does not throw", async () => {
  let closed = 0;
  await closeSessionQuietly({ close: () => { closed += 1; } });
  assert.equal(closed, 1);
});

test("closeSessionQuietly: a synchronously throwing close is swallowed", async () => {
  await closeSessionQuietly({ close: () => { throw new Error("sync boom"); } });
});

test("closeSessionQuietly: an async rejecting close is swallowed", async () => {
  await closeSessionQuietly({ close: async () => { throw new Error("async boom"); } });
});

test("closeSessionQuietly: B is still closed when A's close fails", async () => {
  const closed = [];
  const sessionA = { close: () => { closed.push("a"); throw new Error("a failed"); } };
  const sessionB = { close: async () => { closed.push("b"); } };
  await closeSessionQuietly(sessionA);
  await closeSessionQuietly(sessionB);
  assert.deepEqual(closed, ["a", "b"]);
});