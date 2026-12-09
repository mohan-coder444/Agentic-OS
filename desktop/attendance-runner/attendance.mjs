// Fixed attendance checks for one isolated preview.
//
// The saved snapshot rows are installed in the data tmpfs before the app or
// browser runs. The browser then proves those rows are already visible, adds
// ordinary test rows, restarts the candidate, and checks the Absent view plus
// per-account isolation. The JSON API is read alongside the rendered table so a
// client-only illusion cannot pass.

import assert from "node:assert/strict";

const owner = { account: "room-north", code: "north-demo" };
const other = { account: "room-south", code: "south-demo" };
const newRows = [["Nina Cole", "Present"]];
const labels = { present: "Present", absent: "Absent" };

const display = ({ student, status }) => [student, labels[status]];

export async function runAttendanceChecks({ browser, origin, restart, timeout, record, seedRows }) {
  const contexts = [];
  const unexpected = [];
  const seedDisplay = seedRows.map(display);
  const allDisplay = [...seedDisplay, ...newRows];
  const absentDisplay = [
    ...seedRows.filter((row) => row.status === "absent").map(display),
    ...newRows.filter(([, status]) => status === "Absent"),
  ];

  const open = async () => {
    const context = await browser.newContext({ serviceWorkers: "block" });
    contexts.push(context);
    await context.route("**/*", (route) => {
      if (new URL(route.request().url()).origin === new URL(origin).origin) return route.continue();
      unexpected.push(route.request().url());
      return route.abort("blockedbyclient");
    });
    await context.routeWebSocket("**/*", (socket) => {
      unexpected.push(socket.url());
      socket.close();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(timeout);
    page.setDefaultNavigationTimeout(timeout);
    return { context, page, url: (path) => `${origin}${path}` };
  };

  const check = async (name, fn) => {
    try {
      await fn();
      record(name, true);
    } catch (error) {
      record(name, false, error.message);
      throw new Error(`${name}: ${error.message}`);
    }
  };

  const signIn = async (view, account) => {
    const response = await view.page.goto(view.url("/"));
    assert.equal(response?.status(), 200, "sign-in screen must respond 200");
    await view.page.getByLabel("Account").fill(account.account);
    await view.page.getByLabel("Demo code").fill(account.code);
    await Promise.all([
      view.page.waitForURL(view.url("/attendance")),
      view.page.getByRole("button", { name: "Sign in" }).click(),
    ]);
    await view.page.getByRole("heading", { name: "Attendance" }).waitFor();
  };

  const addRow = async (view, [name, status]) => {
    const { page } = view;
    await page.getByLabel("Student").fill(name);
    await page.getByLabel("Status", { exact: true }).selectOption({ label: status });
    const [response] = await Promise.all([
      page.waitForResponse((result) => result.url() === view.url("/attendance") && result.request().method() === "POST"),
      page.getByRole("button", { name: "Record attendance" }).click(),
    ]);
    assert.equal(response.status(), 303, "record must be persisted by the server");
  };

  const rows = async (view) => {
    const table = view.page.getByRole("table", { name: "Attendance records" });
    await table.waitFor();
    const entries = await table.getByRole("row").filter({ has: view.page.getByRole("cell") }).all();
    return Promise.all(entries.map((entry) => entry.getByRole("cell").allTextContents()));
  };

  const apiRows = async (view) => {
    const result = await view.context.request.get(view.url("/api/attendance"), {
      maxRedirects: 0, timeout,
    });
    assert.equal(result.status(), 200, "owner API must be readable");
    return (await result.json()).map(({ student, status }) => [student, status]);
  };

  try {
    const anonymous = await open();
    await check("sign-in-required", async () => {
      const result = await anonymous.context.request.get(anonymous.url("/api/attendance"), {
        maxRedirects: 0, timeout,
      });
      assert.equal(result.status(), 401, "unauthenticated API must be denied");
    });

    const savedView = await open();
    await check("saved-records", async () => {
      await signIn(savedView, owner);
      assert.deepEqual(await rows(savedView), seedDisplay, "saved rows must already be rendered");
      assert.deepEqual(await apiRows(savedView), seedDisplay, "API must already return the saved rows");
    });

    const ownerView = await open();
    await check("record-and-list", async () => {
      await signIn(ownerView, owner);
      for (const row of newRows) await addRow(ownerView, row);
      await ownerView.page.getByText(newRows[0][0], { exact: true }).waitFor();
      assert.deepEqual(await rows(ownerView), allDisplay, "table must show saved and new rows");
      assert.deepEqual(await apiRows(ownerView), allDisplay, "API must return saved and new rows");
    });

    await check("restart-persistence", async () => {
      await restart();
      const reopened = await open();
      await signIn(reopened, owner);
      assert.deepEqual(await rows(reopened), allDisplay, "saved and new rows must survive a restart");
      assert.deepEqual(await apiRows(reopened), allDisplay, "API must return records after restart");
      // Sessions are process-local in the fixed workflow: sign the long-lived
      // owner context back in so later checks use a valid session.
      await signIn(ownerView, owner);
    });

    await check("absent-filter", async () => {
      const view = await open();
      await signIn(view, owner);
      await view.page.getByRole("link", { name: "Absent", exact: true }).click();
      await view.page.waitForURL(view.url("/attendance?status=absent"));
      assert.deepEqual(await rows(view), absentDisplay, "Absent must show only absent records");
      await view.page.getByRole("link", { name: "All", exact: true }).click();
      await view.page.waitForURL(view.url("/attendance"));
      assert.deepEqual(await rows(view), allDisplay, "All must restore every record");
    });

    await check("owner-isolation", async () => {
      const view = await open();
      await signIn(view, other);
      assert.deepEqual(await rows(view), [], "another account must see no foreign records");
      assert.deepEqual(await apiRows(view), [], "another account's API must be empty");
      for (const row of newRows) await addRow(view, row);
      view.page.setDefaultTimeout(timeout);
      await view.page.getByRole("row").filter({ has: view.page.getByRole("cell", { name: newRows[0][0], exact: true }) }).waitFor();
      assert.deepEqual(await apiRows(view), newRows, "another account must see only its own record");
    });

    await check("owner-unaffected", async () => {
      assert.deepEqual(await apiRows(ownerView), allDisplay, "owner records must stay untouched");
    });

    assert.deepEqual(unexpected, [], "candidate attempted non-loopback HTTP or websocket traffic");
    record("no-external-requests", true);
    record("checks-completed", true);
  } finally {
    await Promise.all(contexts.map((context) => context.close().catch(() => {})));
  }
}
