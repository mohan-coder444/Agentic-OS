import { test } from "node:test";
import assert from "node:assert/strict";
import { deleteApp, initializeApp } from "firebase-admin/app";
import { admin, getAuth } from "../config/firebase.js";
import User from "../models/User.js";
import { googleLogin } from "./authController.js";

test("an invalid sign-in returns only the public authentication envelope", async (t) => {
  const firebaseApp = admin ?? initializeApp({ projectId: "nexus-auth-test" });
  if (!admin) t.after(() => deleteApp(firebaseApp));
  const res = {
    statusCode: 0,
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; return this; },
  };
  await googleLogin({ valid: { body: { idToken: "invalid-token" } } }, res);
  assert.equal(res.statusCode, 401);
  assert.deepEqual(res.body, {
    message: "Invalid or expired token",
    code: "NOT_AUTHENTICATED",
    retryable: false,
  });
});

test("a verifier outage returns a retryable 503 without looking up the user", async (t) => {
  const firebaseApp = admin ?? initializeApp({ projectId: "nexus-auth-test" });
  if (!admin) t.after(() => deleteApp(firebaseApp));
  t.mock.method(getAuth(firebaseApp), "verifyIdToken", async () => {
    throw Object.assign(new Error("Synthetic verifier diagnostic"), { code: "auth/internal-error" });
  });
  const findUser = t.mock.method(User, "findOne");
  const res = {
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; },
  };

  await googleLogin({ valid: { body: { idToken: "test-token" } } }, res);

  assert.equal(res.statusCode, 503);
  assert.deepEqual(res.body, {
    message: "Sign-in service unavailable",
    code: "SERVICE_UNAVAILABLE",
    retryable: true,
  });
  assert.equal(findUser.mock.callCount(), 0);
});

test("a database failure after Firebase verification returns a retryable 503", async (t) => {
  const firebaseApp = admin ?? initializeApp({ projectId: "nexus-auth-test" });
  if (!admin) t.after(() => deleteApp(firebaseApp));
  t.mock.method(getAuth(firebaseApp), "verifyIdToken", async () => ({ uid: "test-user" }));
  t.mock.method(User, "findOne", async () => {
    throw new Error("database connection details");
  });
  const res = {
    status(code) { this.statusCode = code; return this; },
    json(body) { this.body = body; },
  };

  await googleLogin({ valid: { body: { idToken: "verified-by-test-double" } } }, res);

  assert.equal(res.statusCode, 503);
  assert.deepEqual(res.body, {
    message: "Account database unavailable",
    code: "SERVICE_UNAVAILABLE",
    retryable: true,
  });
});
