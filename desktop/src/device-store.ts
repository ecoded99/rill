import { routeAllowed, type Remote, type Route } from "./protocol";

const storageKey = "rill-devices";

function storedRemote(value: unknown): Remote | null {
  if (!value || typeof value !== "object") return null;
  const { host, host_key, label, role, routes } = value as Partial<Remote>;
  // Host identities are unpadded SHA-256 digests and uncompressed P-256 public keys.
  if (typeof host !== "string" || !/^[A-Za-z0-9_-]{43}$/.test(host)
    || typeof host_key !== "string" || !/^B[A-Za-z0-9_-]{86}$/.test(host_key)
    || typeof label !== "string" || label.length > 100 || (role !== "view" && role !== "control")
    || !Array.isArray(routes) || routes.length < 1 || routes.length > 2) return null;

  const allowedRoutes: Route[] = [];
  for (const route of routes) {
    if (typeof route?.base !== "string") return null;
    try {
      if (!routeAllowed(route)) return null;
    } catch {
      return null;
    }
    allowedRoutes.push({ kind: route.kind, base: route.base });
  }
  return { host, host_key, label, role, routes: allowedRoutes };
}

export function loadDevices() {
  const peers: Remote[] = [];
  let temporary = false;
  let damaged = false;
  let stored: string | null = null;
  try {
    stored = localStorage.getItem(storageKey);
  } catch {
    temporary = true;
  }
  if (stored !== null) {
    try {
      const entries: unknown = JSON.parse(stored);
      if (Array.isArray(entries)) {
        const seen = new Set<string>();
        for (const entry of entries) {
          const peer = storedRemote(entry);
          if (!peer || seen.has(peer.host)) {
            damaged = true;
            continue;
          }
          seen.add(peer.host);
          peers.push(peer);
        }
      } else {
        damaged = true;
      }
    } catch {
      damaged = true;
    }
  }
  return {
    peers,
    get temporary() { return temporary; },
    get damaged() { return damaged; },
    save() {
      if (temporary) return;
      try {
        localStorage.setItem(storageKey, JSON.stringify(peers));
        damaged = false;
      } catch {
        temporary = true;
      }
    },
  };
}
