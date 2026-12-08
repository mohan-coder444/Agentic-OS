import assert from "node:assert/strict";
import { test } from "node:test";
import mongoose from "mongoose";
import connectDB from "./connectDB.js";

test("auth retries an initial MongoDB connection failure", async (t) => {
  let attempts = 0;
  t.mock.method(mongoose, "connect", async () => {
    attempts++;
    if (attempts === 1) throw new Error("temporary DNS failure");
  });

  await connectDB();

  assert.equal(attempts, 2);
});
