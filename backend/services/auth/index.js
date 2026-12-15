import express from "express";
import dotenv from "dotenv";
import morgan from "morgan";
import cookieParser from "cookie-parser";
import connectDB from "./config/connectDB.js";
import "./config/firebase.js";
import authRoutes from "./routes/auth.js"; // initializes Firebase admin at startup (logs if key missing)
import { errorHandler } from "../../shared/http/errorHandler.mjs";
import { requireServiceKey } from "../../shared/http/requireServiceKey.mjs";
import { logCookieMode } from "./config/cookies.js";
import path from "path";
import { fileURLToPath } from "url";

dotenv.config({ path: fileURLToPath(new URL(".env", import.meta.url)) });

const port = process.env.PORT || 8001;

const app = express();
app.use(requireServiceKey());
// A Google ID token is a few kilobytes. 64 KB is generous and still small.
app.use(express.json({ limit: '64kb' }));
app.use(express.urlencoded({ limit: '64kb', extended: true }));
app.use(morgan("dev"));
app.use(cookieParser());

// Mount auth routes (gateway strips /auth, so these are reachable at /auth/*)
app.use("/", authRoutes);

// One JSON error shape for every failure (spec §4.4). Registered last, so
// it sees everything the routes and the body parser threw.
app.use(errorHandler);

app.listen(port, async () => {
  console.log(`auth started at ${port}`);
  logCookieMode();
  await connectDB();
});
