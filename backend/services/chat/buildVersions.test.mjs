import { test } from "node:test";
import assert from "node:assert/strict";
import BuildSession from "./models/BuildSession.js";
import {
  listBuildSessions,
  createBuildSession,
  getBuildSession,
  getBuildVersion,
  appendBuildVersion,
  restoreBuildVersion,
  deleteBuildSession,
  buildVersionFilter,
} from "./controllers/buildSessionController.js";
import { chatSchemas } from "./schemas.js";
import {
  buildDetail,
  buildSummary,
  nextBuild,
  effectiveBuildVersion,
  BuildVersionError,
  MAX_BUILD_BYTES,
} from "../../shared/buildVersions.mjs";

const ID1 = "6a909b8f7438323b11ae7601";
const ID2 = "6a909b8f7438323b11ae7602";
const T0 = new Date("2026-01-01T00:00:00.000Z");
const T1 = new Date("2026-01-02T00:00:00.000Z");
const T2 = new Date("2026-01-03T00:00:00.000Z");

const mainFiles = (heading) => [
  { name: "index.html", content: `<h1>${heading}</h1>` },
  { name: "style.css", content: "body { color: black; }" },
];

// A pre-change document: no `version` field and no `history` field at all.
function legacyDoc(over = {}) {
  return {
    _id: ID1,
    userId: "u1",
    title: "Landing",
    prompt: "make a landing page",
    modelUsed: "auto",
    files: mainFiles("Original"),
    createdAt: T0,
    updatedAt: T1,
    ...over,
  };
}

function v1Snapshot(over = {}) {
  return {
    version: 1,
    prompt: "make a landing page",
    modelUsed: "auto",
    files: mainFiles("Original"),
    updatedAt: T1,
    ...over,
  };
}

function v2Doc(over = {}) {
  return legacyDoc({
    version: 2,
    files: mainFiles("Edited"),
    prompt: "change the heading",
    updatedAt: T2,
    history: [v1Snapshot()],
    ...over,
  });
}

function mockRes() {
  return {
    statusCode: 200,
    body: null,
    status(code) {
      this.statusCode = code;
      return this;
    },
    json(body) {
      this.body = body;
      return this;
    },
  };
}

function mockReq({ userId = "u1", headers = {}, params = {}, body } = {}) {
  return {
    headers: { "x-user-id": userId, ...headers },
    params,
    body,
    valid: { body, params },
  };
}

const appendReq = (over = {}) =>
  mockReq({
    headers: { "x-from-agent": "true" },
    params: { id: ID1 },
    body: {
      expectedVersion: 1,
      prompt: "change the heading",
      files: mainFiles("Edited"),
      modelUsed: "auto",
    },
    ...over,
  });

// --- In-memory stand-in for the Mongoose model -----------------------------
// findOneAndUpdate matches and mutates synchronously (no await in between),
// mirroring MongoDB's atomic single-document update. That is what makes the
// concurrent-edit test below a real race check rather than a coin flip.

function matchesFilter(doc, filter) {
  return Object.entries(filter).every(([key, cond]) => {
    if (key === "$or") return cond.some((sub) => matchesFilter(doc, sub));
    if (key === "$and") return cond.every((sub) => matchesFilter(doc, sub));
    if (cond && typeof cond === "object" && !(cond instanceof Date) && !Array.isArray(cond)) {
      if ("$exists" in cond) {
        const exists = key in doc && doc[key] !== undefined;
        return cond.$exists ? exists : !exists;
      }
    }
    return String(doc[key]) === String(cond);
  });
}

function installFake(seedDocs = []) {
  const store = new Map(seedDocs.map((d) => [String(d._id), structuredClone(d)]));
  const calls = { findOne: 0, findOneAndUpdate: 0, create: 0, deleteOne: 0 };
  let seq = 100;
  const originals = {
    findOne: BuildSession.findOne,
    find: BuildSession.find,
    create: BuildSession.create,
    findOneAndUpdate: BuildSession.findOneAndUpdate,
    deleteOne: BuildSession.deleteOne,
  };
  const findStored = (filter) => [...store.values()].find((d) => matchesFilter(d, filter)) || null;

  BuildSession.findOne = async (filter) => {
    calls.findOne += 1;
    const doc = findStored(filter);
    return doc ? structuredClone(doc) : null;
  };
  BuildSession.find = (filter) => {
    const rows = [...store.values()].filter((d) => matchesFilter(d, filter));
    const query = {
      select(projection) {
        query._projection = projection;
        return query;
      },
      sort(spec) {
        const dir = Object.values(spec)[0] === -1 ? -1 : 1;
        const sorted = [...rows].sort(
          (a, b) => dir * (new Date(a.updatedAt).getTime() - new Date(b.updatedAt).getTime())
        );
        let out = sorted.map((d) => structuredClone(d));
        if (typeof query._projection === "string") {
          for (const token of query._projection.split(/\s+/).filter(Boolean)) {
            if (token.startsWith("-")) {
              const field = token.slice(1);
              out = out.map((d) => {
                const copy = { ...d };
                delete copy[field];
                return copy;
              });
            }
          }
        }
        return Promise.resolve(out);
      },
    };
    return query;
  };
  BuildSession.create = async (doc) => {
    calls.create += 1;
    seq += 1;
    const stored = {
      _id: String(seq).padStart(24, "0"),
      createdAt: new Date(),
      updatedAt: new Date(),
      ...structuredClone(doc),
    };
    store.set(String(stored._id), stored);
    return structuredClone(stored);
  };
  BuildSession.findOneAndUpdate = async (filter, update) => {
    calls.findOneAndUpdate += 1;
    const doc = findStored(filter);
    if (!doc) return null;
    if (update.$set) {
      for (const [k, v] of Object.entries(update.$set)) doc[k] = structuredClone(v);
    }
    if (update.$push) {
      for (const [k, v] of Object.entries(update.$push)) {
        if (!Array.isArray(doc[k])) doc[k] = [];
        doc[k].push(structuredClone(v));
      }
    }
    if (!update.$set?.updatedAt) doc.updatedAt = new Date();
    return structuredClone(doc);
  };
  BuildSession.deleteOne = async (filter) => {
    calls.deleteOne += 1;
    const doc = findStored(filter);
    if (!doc) return { deletedCount: 0 };
    store.delete(String(doc._id));
    return { deletedCount: 1 };
  };

  return {
    store,
    calls,
    restore() {
      Object.assign(BuildSession, originals);
    },
  };
}

// --- Shared pure functions ---------------------------------------------------

test("a legacy document without a version field reads as version 1", () => {
  const legacy = legacyDoc();
  const detail = buildDetail(legacy);
  assert.equal(detail.version, 1);
  assert.equal(effectiveBuildVersion(legacy), 1);
  assert.deepEqual(detail.files, mainFiles("Original"));
  assert.equal(detail.versions.length, 1);
  assert.equal(detail.versions[0].version, 1);
  assert.equal(detail.versions[0].prompt, "make a landing page");
  assert.equal("files" in detail.versions[0], false);
  assert.equal("history" in detail, false);
  assert.equal("userId" in detail, false);
});

test("buildDetail, nextBuild and buildSummary do not mutate their input", () => {
  const doc = v2Doc();
  const before = structuredClone(doc);
  const detail = buildDetail(doc);
  detail.files[0].content = "mutated by caller";
  detail.versions[0].prompt = "mutated by caller";
  const next = nextBuild(doc, {
    expectedVersion: 2,
    prompt: "third edit",
    files: mainFiles("Third"),
    modelUsed: "auto",
  });
  next.files[0].content = "mutated by caller";
  next.history[0].files[0].content = "mutated by caller";
  assert.deepEqual(doc, before);
});

test("appending moves the former latest into history and bumps the version", () => {
  const doc = legacyDoc();
  const next = nextBuild(doc, {
    expectedVersion: 1,
    prompt: "change the heading",
    files: mainFiles("Edited"),
    modelUsed: "auto",
  });
  assert.equal(next.version, 2);
  assert.equal(next.prompt, "change the heading");
  assert.deepEqual(next.files, mainFiles("Edited"));
  assert.equal(next.history.length, 1);
  assert.equal(next.history[0].version, 1);
  assert.deepEqual(next.history[0].files, mainFiles("Original"));

  const latest = buildDetail(next);
  assert.equal(latest.version, 2);
  assert.deepEqual(latest.versions.map((v) => v.version), [1, 2]);

  const first = buildDetail(next, 1);
  assert.equal(first.version, 1);
  assert.deepEqual(first.files, mainFiles("Original"));
});

test("a stale expectedVersion is a typed 409 BUILD_CONFLICT", () => {
  assert.throws(
    () =>
      nextBuild(legacyDoc(), {
        expectedVersion: 7,
        prompt: "stale edit",
        files: mainFiles("Stale"),
      }),
    (err) => {
      assert.ok(err instanceof BuildVersionError);
      assert.equal(err.status, 409);
      assert.equal(err.code, "BUILD_CONFLICT");
      assert.equal(err.retryable, false);
      assert.ok(err.message.length > 0);
      return true;
    }
  );
});

test("restoring version 1 of a version-2 build creates version 3 with v1 files", () => {
  const next = nextBuild(v2Doc(), { expectedVersion: 2, version: 1 });
  assert.equal(next.version, 3);
  assert.deepEqual(next.files, mainFiles("Original"));
  assert.equal(next.prompt, "make a landing page");
  assert.deepEqual(next.history.map((h) => h.version), [1, 2]);
  assert.deepEqual(buildDetail(next).versions.map((v) => v.version), [1, 2, 3]);
});

test("restoring or reading a version that does not exist is a typed 404", () => {
  assert.throws(
    () => nextBuild(v2Doc(), { expectedVersion: 2, version: 9 }),
    (err) => err instanceof BuildVersionError && err.status === 404 && err.code === "NOT_FOUND"
  );
  assert.throws(
    () => buildDetail(v2Doc(), 9),
    (err) => err instanceof BuildVersionError && err.status === 404 && err.code === "NOT_FOUND"
  );
});

test("append and restore past the 8 MiB serialized limit fail with 413 and leave the document unchanged", () => {
  const big = "x".repeat(5_000_000);
  const doc = legacyDoc({ files: [{ name: "index.html", content: big }] });
  const before = structuredClone(doc);

  assert.throws(
    () =>
      nextBuild(doc, {
        expectedVersion: 1,
        prompt: "too big",
        files: [{ name: "index.html", content: big }],
        modelUsed: "auto",
      }),
    (err) => {
      assert.ok(err instanceof BuildVersionError);
      assert.equal(err.status, 413);
      assert.equal(err.code, "PAYLOAD_TOO_LARGE");
      return true;
    }
  );
  assert.deepEqual(doc, before);

  const v2 = legacyDoc({
    version: 2,
    prompt: "second",
    files: [{ name: "index.html", content: big }],
    history: [
      { version: 1, prompt: "first", modelUsed: "auto", files: [{ name: "index.html", content: big }], updatedAt: T1 },
    ],
  });
  const beforeV2 = structuredClone(v2);
  assert.throws(
    () => nextBuild(v2, { expectedVersion: 2, version: 1 }),
    (err) => err instanceof BuildVersionError && err.status === 413
  );
  assert.deepEqual(v2, beforeV2);
  assert.ok(MAX_BUILD_BYTES === 8 * 1024 * 1024);
});

test("buildSummary is metadata only: effective version, no files or history", () => {
  const summary = buildSummary(v2Doc());
  assert.equal(summary.version, 2);
  assert.equal(summary._id, ID1);
  assert.equal("files" in summary, false);
  assert.equal("history" in summary, false);
});

test("the legacy conditional filter matches a missing version field as version 1", () => {
  const filter = buildVersionFilter(ID1, "u1", 1);
  assert.equal(filter._id, ID1);
  assert.equal(filter.userId, "u1");
  assert.ok(
    filter.$or.some((c) => c.version && c.version.$exists === false),
    "missing-version branch is required for legacy documents"
  );
  assert.ok(filter.$or.some((c) => c.version === 1));
  assert.deepEqual(buildVersionFilter(ID1, "u1", 3), { _id: ID1, userId: "u1", version: 3 });
});

// --- Schemas -----------------------------------------------------------------

test("append and restore bodies require a positive expectedVersion", () => {
  const append = chatSchemas.appendBuildVersion.body;
  assert.equal(
    append.safeParse({ expectedVersion: 1, prompt: "p", files: mainFiles("X") }).success,
    true
  );
  assert.equal(append.safeParse({ prompt: "p" }).success, false);
  assert.equal(append.safeParse({ expectedVersion: 0, prompt: "p" }).success, false);
  assert.equal(append.safeParse({ expectedVersion: 1.5, prompt: "p" }).success, false);

  const restore = chatSchemas.restoreBuild.body;
  assert.equal(restore.safeParse({ expectedVersion: 2, version: 1 }).success, true);
  assert.equal(restore.safeParse({ expectedVersion: 2 }).success, false);
  assert.equal(restore.safeParse({ expectedVersion: 2, version: 0 }).success, false);
});

test("the version param is coerced to a positive integer", () => {
  const params = chatSchemas.buildVersionParams.params;
  const ok = params.safeParse({ id: ID1, version: "2" });
  assert.equal(ok.success, true);
  assert.equal(ok.data.version, 2);
  assert.equal(params.safeParse({ id: ID1, version: "0" }).success, false);
  assert.equal(params.safeParse({ id: ID1, version: "abc" }).success, false);
});

// --- Controller against the fake store ---------------------------------------

test("create still makes a version-1 build and answers { build } with 201", async () => {
  const fake = installFake();
  try {
    const res = mockRes();
    await createBuildSession(
      mockReq({ body: { prompt: "make a landing page", files: mainFiles("Original"), modelUsed: "auto" } }),
      res
    );
    assert.equal(res.statusCode, 201);
    assert.equal(res.body.build.version, 1);
    assert.deepEqual(res.body.build.files, mainFiles("Original"));
    assert.deepEqual(res.body.build.versions.map((v) => v.version), [1]);
  } finally {
    fake.restore();
  }
});

test("a legacy build reads back as version 1 through the controller", async () => {
  const fake = installFake([legacyDoc()]);
  try {
    const res = mockRes();
    await getBuildSession(mockReq({ params: { id: ID1 } }), res);
    assert.equal(res.statusCode, 200);
    const legacy = res.body.build;
    assert.equal(legacy.version, 1);
    assert.deepEqual(legacy.versions.map((v) => v.version), [1]);

    const resV1 = mockRes();
    await getBuildVersion(mockReq({ params: { id: ID1, version: 1 } }), resV1);
    assert.equal(resV1.statusCode, 200);
    assert.equal(resV1.body.build.version, 1);
    assert.deepEqual(resV1.body.build.files, mainFiles("Original"));
  } finally {
    fake.restore();
  }
});

test("two concurrent first edits of a legacy build produce exactly one success", async () => {
  const fake = installFake([legacyDoc()]);
  try {
    const first = mockRes();
    const second = mockRes();
    const statuses = await Promise.all([
      appendBuildVersion(appendReq(), first),
      appendBuildVersion(
        appendReq({
          body: {
            expectedVersion: 1,
            prompt: "a different edit",
            files: mainFiles("Other"),
            modelUsed: "auto",
          },
        }),
        second
      ),
    ]).then(() => [first.statusCode, second.statusCode].sort((a, b) => a - b));
    assert.deepEqual(statuses, [200, 409]);

    const loser = [first, second].find((r) => r.statusCode === 409);
    assert.equal(loser.body.code, "BUILD_CONFLICT");
    assert.equal(loser.body.retryable, false);

    const stored = fake.store.get(ID1);
    assert.equal(stored.version, 2);
    assert.equal(stored.history.length, 1);
    assert.equal(stored.history[0].version, 1);
    assert.deepEqual(stored.history[0].files, mainFiles("Original"));
  } finally {
    fake.restore();
  }
});

test("a browser (non-agent) append is refused with 403 before any write", async () => {
  const fake = installFake([legacyDoc()]);
  try {
    const res = mockRes();
    await appendBuildVersion(appendReq({ headers: {} }), res);
    assert.equal(res.statusCode, 403);
    assert.equal(res.body.code, "FORBIDDEN");
    assert.equal(fake.calls.findOneAndUpdate, 0);
    const stored = fake.store.get(ID1);
    assert.equal(effectiveBuildVersion(stored), 1);
    assert.equal(stored.history, undefined);
  } finally {
    fake.restore();
  }
});

test("a foreign build answers 404 for read, version read, restore and delete", async () => {
  const fake = installFake([v2Doc()]);
  try {
    const attempts = [
      async (res) => getBuildSession(mockReq({ userId: "u2", params: { id: ID1 } }), res),
      async (res) => getBuildVersion(mockReq({ userId: "u2", params: { id: ID1, version: 1 } }), res),
      async (res) =>
        restoreBuildVersion(
          mockReq({ userId: "u2", params: { id: ID1 }, body: { expectedVersion: 2, version: 1 } }),
          res
        ),
      async (res) => deleteBuildSession(mockReq({ userId: "u2", params: { id: ID1 } }), res),
    ];
    for (const attempt of attempts) {
      const res = mockRes();
      await attempt(res);
      assert.equal(res.statusCode, 404);
      assert.equal(res.body.code, "NOT_FOUND");
    }
    assert.ok(fake.store.has(ID1), "foreign attempts must not delete the build");
    assert.equal(fake.store.get(ID1).version, 2);
  } finally {
    fake.restore();
  }
});

test("restoring version 1 through the controller creates version 3", async () => {
  const fake = installFake([v2Doc()]);
  try {
    const res = mockRes();
    await restoreBuildVersion(
      mockReq({ params: { id: ID1 }, body: { expectedVersion: 2, version: 1 } }),
      res
    );
    assert.equal(res.statusCode, 200);
    assert.equal(res.body.build.version, 3);
    assert.deepEqual(res.body.build.files, mainFiles("Original"));
    assert.deepEqual(res.body.build.versions.map((v) => v.version), [1, 2, 3]);

    const v1 = mockRes();
    await getBuildVersion(mockReq({ params: { id: ID1, version: 1 } }), v1);
    assert.deepEqual(v1.body.build.files, mainFiles("Original"));
    const v2 = mockRes();
    await getBuildVersion(mockReq({ params: { id: ID1, version: 2 } }), v2);
    assert.deepEqual(v2.body.build.files, mainFiles("Edited"));
  } finally {
    fake.restore();
  }
});

test("a capacity failure through the controller leaves the stored build unchanged", async () => {
  const big = "x".repeat(5_000_000);
  const seeded = legacyDoc({ files: [{ name: "index.html", content: big }] });
  const fake = installFake([seeded]);
  try {
    const res = mockRes();
    await appendBuildVersion(
      appendReq({
        body: {
          expectedVersion: 1,
          prompt: "too big",
          files: [{ name: "index.html", content: big }],
          modelUsed: "auto",
        },
      }),
      res
    );
    assert.equal(res.statusCode, 413);
    assert.equal(res.body.code, "PAYLOAD_TOO_LARGE");
    assert.equal(fake.calls.findOneAndUpdate, 0);
    assert.deepEqual(fake.store.get(ID1), seeded);
  } finally {
    fake.restore();
  }
});

test("the list excludes files and history but keeps the effective version", async () => {
  const fake = installFake([
    legacyDoc(),
    legacyDoc({ _id: ID2, title: "Second", version: 2, history: [v1Snapshot()], updatedAt: T2 }),
  ]);
  try {
    const res = mockRes();
    await listBuildSessions(mockReq({}), res);
    assert.equal(res.statusCode, 200);
    assert.equal(res.body.builds.length, 2);
    for (const row of res.body.builds) {
      assert.equal("files" in row, false);
      assert.equal("history" in row, false);
    }
    const byId = Object.fromEntries(res.body.builds.map((b) => [b._id, b]));
    assert.equal(byId[ID1].version, 1);
    assert.equal(byId[ID2].version, 2);
  } finally {
    fake.restore();
  }
});

test("delete removes the whole build for its owner", async () => {
  const fake = installFake([v2Doc()]);
  try {
    const res = mockRes();
    await deleteBuildSession(mockReq({ params: { id: ID1 } }), res);
    assert.equal(res.statusCode, 200);
    assert.equal(fake.store.has(ID1), false);

    const after = mockRes();
    await getBuildSession(mockReq({ params: { id: ID1 } }), after);
    assert.equal(after.statusCode, 404);
  } finally {
    fake.restore();
  }
});

test("a stale append on a versioned build is 409 BUILD_CONFLICT", async () => {
  const fake = installFake([v2Doc()]);
  try {
    const res = mockRes();
    await appendBuildVersion(
      appendReq({ body: { expectedVersion: 1, prompt: "stale", files: mainFiles("Stale") } }),
      res
    );
    assert.equal(res.statusCode, 409);
    assert.equal(res.body.code, "BUILD_CONFLICT");
    assert.equal(fake.store.get(ID1).version, 2);
  } finally {
    fake.restore();
  }
});
