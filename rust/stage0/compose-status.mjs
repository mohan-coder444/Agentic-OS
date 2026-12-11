// Reads `docker compose ps -a --format "{{.Service}}|{{.State}}"` output.
// Services use `restart: unless-stopped`, so a crashed container is usually
// seen as "restarting" rather than "exited"; both count as stopped.
const STOPPED = new Set(["exited", "dead", "restarting"]);

export function exitedServices(psOutput) {
  const names = [];
  for (const line of String(psOutput).split(/\r?\n/)) {
    const [service, state] = line.trim().split("|");
    if (service && STOPPED.has(String(state).trim().toLowerCase())) names.push(service.trim());
  }
  return names;
}
