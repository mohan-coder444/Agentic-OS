import express from "express";
import dotenv from "dotenv";
import morgan from "morgan";
import cookieParser from "cookie-parser";
import connectDB from "./config/connectDB.js";
import chatRoutes from "./routes/chat.js";
import { errorHandler } from "../../shared/http/errorHandler.mjs";
import { requireServiceKey } from "../../shared/http/requireServiceKey.mjs";
import { fileURLToPath } from "url";

dotenv.config({ path: fileURLToPath(new URL(".env", import.meta.url)) });

const port = process.env.PORT || 8002;

const app = express();
app.use(requireServiceKey());
// A request body over 5 MB is refused by the service with a JSON 413, not
// buffered. The gateway forwards the body unparsed (Step 8), so this is the
// only limit that answers on a large body.
app.use(express.json({ limit: '5mb' }));
app.use(express.urlencoded({ limit: '5mb', extended: true }));
app.use(morgan("dev"));
app.use(cookieParser());

app.use("/", chatRoutes);

// One JSON error shape for every failure (spec §4.4). Registered last, so
// it sees everything the routes and the body parser threw.
app.use(errorHandler);

app.listen(port, async () => {
  console.log(`chat started at ${port}`);
  await connectDB();
});
