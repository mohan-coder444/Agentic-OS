// Runner for the desktop package's assertion harness.
//
//   node smoke.run.mjs
//
// It imports the harness first, so every case in smoke.test.mjs — including
// the ones later tasks append to that file — is registered before the suite
// starts. Running the suite from a separate module is what prevents a case
// registered after the runner began from being silently skipped.

import { summary } from "./smoke.test.mjs";

// The harness prints nothing *while* a case is running, so the watchdog's
// quiet window must be LONGER than the harness's per-case bound — otherwise
// the watchdog reports a slow-but-failing case before the harness can name
// it, and a legitimate long case is failed by the watchdog instead of being
// allowed to finish. Both values are read from the same environment
// variable so they cannot drift apart.
const CASE_TIMEOUT_MS = readPositiveInt(process.env.NEXUS_TEST_CASE_TIMEOUT_MS, 30000);
const WATCHDOG_IDLE_MS = CASE_TIMEOUT_MS + 2000;
const WATCHDOG_TICK_MS = 250;

// `process.exit()` does not wait for pending writes, and on POSIX a pipe is
// written asynchronously — so a large tail of output, including the tally,
// can be dropped. Flushing first keeps the report complete. The timeout means
// a stream that never drains cannot hang the command.
const FLUSH_TIMEOUT_MS = 1000;

function readPositiveInt(raw, fallback) {
  const parsed = Number.parseInt(raw ?? "", 10);
  return Number.isInteger(parsed) && parsed > 0 ? parsed : fallback;
}

let exiting = false;

async function exitWithCode(code) {
  if (exiting) return;
  exiting = true;
  await flushOutput();
  process.exit(code);
}

async function flushOutput() {
  await Promise.all([flushStream(process.stdout), flushStream(process.stderr)]);
}

function flushStream(stream) {
  return new Promise((resolve) => {
    if (stream.destroyed || stream.writableEnded) return resolve();
    let settled = false;
    let timer = null;
    const done = () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve();
    };
    // The timer is not unref'd: it guarantees the promise settles even if the
    // write callback never fires.
    timer = setTimeout(done, FLUSH_TIMEOUT_MS);
    stream.once("error", done);
    try {
      stream.write("", done);
    } catch {
      done();
    }
  });
}

let lastActivityAt = Date.now();
const originalLog = console.log;
console.log = (...args) => {
  lastActivityAt = Date.now();
  originalLog(...args);
};

let quietSince = null;
const watchdog = setInterval(() => {
  if (Date.now() - lastActivityAt < WATCHDOG_IDLE_MS) {
    quietSince = null;
    return;
  }
  if (quietSince === null) {
    quietSince = Date.now();
    return;
  }
  originalLog("\nwatchdog: the suite did not settle — ending the process");
  void exitWithCode(1);
}, WATCHDOG_TICK_MS);
watchdog.unref();

const failures = await summary();
await exitWithCode(failures > 0 ? 1 : 0);
