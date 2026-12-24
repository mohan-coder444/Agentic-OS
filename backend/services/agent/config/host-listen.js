export function getAgentHosts(hostValue) {
  const configuredHosts = (hostValue || "")
    .split(",")
    .map((host) => host.trim())
    .filter(Boolean);
  return [...new Set(configuredHosts.length ? configuredHosts : ["127.0.0.1", "::1"])];
}

async function closeServers(servers) {
  await Promise.all(servers.map((server) => new Promise((resolve) => {
    if (!server.listening) return resolve();
    server.close(() => resolve());
  })));
}

export async function listenOnHosts(app, port, hosts) {
  const servers = [];
  const readiness = [];

  try {
    for (const host of hosts) {
      const server = app.listen(port, host);
      servers.push(server);
      readiness.push(new Promise((resolve, reject) => {
        server.once("listening", resolve);
        server.once("error", reject);
      }));
    }
  } catch (error) {
    await closeServers(servers);
    throw error;
  }

  const results = await Promise.allSettled(readiness);
  const failure = results.find((result) => result.status === "rejected");
  if (failure) {
    await closeServers(servers);
    throw failure.reason;
  }
  return servers;
}

// Desktop sidecar only: the app asks the agent to exit by closing its
// stdin. The listeners stop accepting, idle connections close, and the
// process exits 0 once the open requests drain, or after `graceMs`.
export function closeOnInputEnd(servers, {
  input = process.stdin,
  exit = (code) => process.exit(code),
  graceMs = 2000,
} = {}) {
  let closing = false;
  const close = () => {
    if (closing) return;
    closing = true;
    const timer = setTimeout(() => exit(0), graceMs);
    timer.unref?.();
    const closed = closeServers(servers);
    for (const server of servers) server.closeIdleConnections?.();
    closed.then(() => {
      clearTimeout(timer);
      exit(0);
    });
  };
  input.once("end", close);
  input.once("close", close);
  input.once("error", close);
  input.resume();
}