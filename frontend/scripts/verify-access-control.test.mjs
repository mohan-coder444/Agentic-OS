import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  ACCESS_CHECK_STEPS,
  cleanupAccessCheckResources,
  parseArgs,
  replayEnvironmentRoot,
  sessionPathsAreNotServed,
  vectorKeylessRefused,
} from "./verify-access-control.mjs";
import { assertIsolatedProfile, createTestSession } from "./test-session.mjs";

async function withTempDir(run) {
  const dir = mkdtempSync(join(tmpdir(), "nexus-task10-test-"));
  try {
    await run(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("refuses_real_local_app_data", async () => {
  await withTempDir(async (dir) => {
    const profile = join(dir, "profile");
    mkdirSync(profile);
    await assert.rejects(
      createTestSession({
        localAppData: profile,
        realLocalAppData: profile,
        userId: "synthetic-user",
        name: "Synthetic",
        email: "synthetic@example.invalid",
        signToken: () => "synthetic-token",
      }),
      /isolated profile/i,
    );
  });
});

test("refuses_junction_aliases_of_real_local_app_data", async () => {
  await withTempDir(async (dir) => {
    const realProfile = join(dir, "real-profile");
    const alias = join(dir, "profile-alias");
    mkdirSync(realProfile);
    symlinkSync(realProfile, alias, "junction");
    assert.throws(
      () => assertIsolatedProfile(alias, realProfile),
      /isolated profile/i,
    );
  });
});

test("step_labels_match_list", () => {
  for (const label of [
    "0. a public route with a query string still answers",
    "1. signed out: /cookbook/models is refused",
    "2. signed in: /cookbook/models answers",
    "4. a token without a session id is refused",
    "5a. A can store a document",
    "5b. B cannot find A's document",
    "5c. A finds their own document",
    "6a. B cannot write into A's documents via metadata",
    "6b. B's document is stored under B instead",
    "7. a forged x-user-id without a cookie is refused",
    "8. Vector routes refuse a request without the service key",
    "9a. Agent port 8003 answers on loopback",
    "9b. Agent port 8003 and vector port 8007 are closed on the LAN address",
    "9c. No route serves the session file",
    "3. after logout the old cookie is refused",
  ]) {
    assert.ok(ACCESS_CHECK_STEPS.includes(label), `missing step label: ${label}`);
  }
});

test("local_app_data_argument_is_required_and_unambiguous", () => {
  assert.throws(() => parseArgs([]), /--local-app-data/);
  assert.deepEqual(parseArgs(["--local-app-data", "D:\\isolated-profile"]), {
    localAppData: "D:\\isolated-profile",
  });
  assert.throws(
    () => parseArgs(["--local-app-data", "D:\\one", "--local-app-data", "D:\\two"]),
    /--local-app-data/,
  );
});

test("replay_environment_uses_the_stage_zero_test_root", () => {
  const previous = process.env.NEXUS_TEST_ROOT;
  process.env.NEXUS_TEST_ROOT = "D:\\synthetic-test-root";
  try {
    assert.equal(replayEnvironmentRoot(), "D:\\synthetic-test-root");
  } finally {
    if (previous === undefined) delete process.env.NEXUS_TEST_ROOT;
    else process.env.NEXUS_TEST_ROOT = previous;
  }
});

test("session_route_transport_errors_do_not_count_as_access_denials", () => {
  const hidden = Array.from({ length: 16 }, () => ({ status: 404, error: false }));
  assert.equal(sessionPathsAreNotServed(hidden), true);
  assert.equal(sessionPathsAreNotServed([...hidden.slice(1), { status: 0, error: true }]), false);
  assert.equal(sessionPathsAreNotServed([...hidden.slice(1), { status: 200, error: false }]), false);
  assert.equal(sessionPathsAreNotServed([]), false);
});

test("stops_stack_before_independent_session_cleanup", async () => {
  const calls = [];
  const clean = await cleanupAccessCheckResources({
    stack: {
      async stop() {
        calls.push("stop");
        return true;
      },
    },
    sessions: [
      { close() { calls.push("close-a"); throw new Error("synthetic close failure"); } },
      { close() { calls.push("close-b"); } },
    ],
  });
  assert.equal(clean, false);
  assert.deepEqual(calls, ["stop", "close-a", "close-b"]);
});

test("session_written_to_file", async () => {
  await withTempDir(async (dir) => {
    const profile = join(dir, "isolated-profile");
    const realProfile = join(dir, "real-profile");
    mkdirSync(realProfile);
    const sessionsDir = join(profile, "Nexus AI", "Sessions");
    mkdirSync(sessionsDir, { recursive: true });
    const sessionFile = join(sessionsDir, "sessions.json");
    const existing = {
      version: 1,
      entries: {
        "session:keep-me": { value: '{"userId":"existing"}', expires_at: 1893456000 },
      },
    };
    writeFileSync(sessionFile, JSON.stringify(existing));

    const session = await createTestSession({
      localAppData: profile,
      realLocalAppData: realProfile,
      userId: "synthetic-user",
      name: "Synthetic",
      email: "synthetic@example.invalid",
      ttlSeconds: 3600,
      signToken: () => "synthetic-token",
    });
    assert.equal(session.token, "synthetic-token");
    assert.match(session.sid, /^[0-9a-f-]{36}$/i);
    let file = JSON.parse(readFileSync(sessionFile, "utf8"));
    assert.equal(file.version, 1);
    assert.deepEqual(file.entries["session:keep-me"], existing.entries["session:keep-me"]);
    assert.deepEqual(
      Object.keys(file.entries[`session:${session.sid}`]).sort(),
      ["expires_at", "value"],
    );
    assert.deepEqual(JSON.parse(file.entries[`session:${session.sid}`].value), {
      userId: "synthetic-user",
      createdAt: JSON.parse(file.entries[`session:${session.sid}`].value).createdAt,
    });

    await session.close();
    file = JSON.parse(readFileSync(sessionFile, "utf8"));
    assert.deepEqual(Object.keys(file.entries), ["session:keep-me"]);
  });
});

function writeLegacyEnvFiles(dir) {
  const authDir = join(dir, "backend", "services", "auth");
  mkdirSync(authDir, { recursive: true });
  writeFileSync(join(dir, ".env"), "REDIS_PASSWORD=synthetic-redis-password\n");
  writeFileSync(join(authDir, ".env"), "JWT_SECRET=synthetic-jwt-secret\n");
}

for (const [name, extra] of [
  ["omitted_local_app_data_is_refused_without_redis", {}],
  ["explicit_undefined_local_app_data_is_refused_without_redis", { localAppData: undefined }],
  ["a_truthy_non_boolean_opt_in_is_refused_without_redis", { legacyRedis: "false" }],
]) {
  test(name, async () => {
    await withTempDir(async (dir) => {
      writeLegacyEnvFiles(dir);
      let redisCalls = 0;
      await assert.rejects(
        createTestSession({
          root: dir,
          userId: "legacy-user",
          name: "Legacy",
          email: "legacy@example.invalid",
          signToken: () => "synthetic-token",
          redisCommandsImpl: async () => {
            redisCalls += 1;
            return ["+OK"];
          },
          ...extra,
        }),
        { message: "A test session needs localAppData, or legacyRedis: true for the legacy Redis path" },
      );
      assert.equal(redisCalls, 0);
    });
  });
}

test("legacy_redis_opt_in_uses_fake_redis", async () => {
  await withTempDir(async (dir) => {
    writeLegacyEnvFiles(dir);

    let redisCall;
    const session = await createTestSession({
      root: dir,
      legacyRedis: true,
      userId: "legacy-user",
      name: "Legacy",
      email: "legacy@example.invalid",
      ttlSeconds: 120,
      signToken: (claims, ttlSeconds) => {
        assert.equal(claims.userId, "legacy-user");
        assert.equal(ttlSeconds, 120);
        return "synthetic-legacy-token";
      },
      redisCommandsImpl: async (password, commands) => {
        redisCall = { password, commands };
        return ["+OK"];
      },
    });

    assert.equal(session.token, "synthetic-legacy-token");
    assert.match(session.sid, /^[0-9a-f-]{36}$/i);
    assert.equal(redisCall.password, "synthetic-redis-password");
    assert.equal(redisCall.commands.length, 1);
    assert.deepEqual(
      redisCall.commands[0].slice(0, 2),
      ["SET", `session:${session.sid}`],
    );
    assert.match(redisCall.commands[0][2], /"userId":"legacy-user"/);
    assert.deepEqual(redisCall.commands[0].slice(3), ["EX", "120"]);
    await session.close();
  });
});

test("keyless_vector_request_must_get_the_key_guard_403", () => {
  assert.equal(vectorKeylessRefused({ status: 403 }), true);
  for (const status of [200, 401, 404, 500]) assert.equal(vectorKeylessRefused({ status }), false);
  assert.equal(vectorKeylessRefused({ error: "ECONNREFUSED" }), false);
});
