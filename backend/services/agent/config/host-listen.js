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
