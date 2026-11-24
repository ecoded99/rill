export type Role = "view" | "control";
export type Route = { kind: "tailscale" | "kamatera"; base: string };
export type Remote = { host: string; host_key: string; label: string; routes: Route[]; role: Role };
export type Invitation = Remote & { v: 1; code: string };
type Identity = { key: CryptoKey; public_key: string };
type Envelope = { action: string; nonce: string; public_key: string; data: string; proof: string };
type Reply = { data: string; proof: string };

const encoder = new TextEncoder();
const decoder = new TextDecoder();

export function base64(data: Uint8Array): string {
  let binary = "";
  for (const byte of data) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}

export function bytes(value: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(atob(value.replaceAll("-", "+").replaceAll("_", "/")), x => x.charCodeAt(0));
}

export function routeAllowed(route: Route): boolean {
  const parsed = new URL(route.base);
  if (parsed.username || parsed.password || parsed.search || parsed.hash || parsed.pathname !== "/") return false;
  if (route.kind === "kamatera") return parsed.protocol === "https:";
  if (route.kind !== "tailscale" || !["http:", "https:"].includes(parsed.protocol)) return false;
  const parts = parsed.hostname.split(".").map(Number);
  return parsed.hostname === "127.0.0.1"
    || (parts.length === 4 && parts[0] === 100 && parts[1] >= 64 && parts[1] < 128)
    || parsed.hostname.startsWith("[fd7a:115c:a1e0:");
}

export async function readInvite(value: string): Promise<Invitation> {
  const code = value.trim();
  if (!code.startsWith("rill1.") || code.length > 3000) throw new Error("Paste a Rill pairing code.");
  const invite = JSON.parse(decoder.decode(bytes(code.slice(6)))) as Invitation;
  if (invite.v !== 1 || !["view", "control"].includes(invite.role)
    || !Array.isArray(invite.routes) || invite.routes.length < 1 || invite.routes.length > 2
    || !invite.routes.every(routeAllowed) || bytes(invite.code).length !== 24
    || typeof invite.label !== "string" || invite.label.length > 100) throw new Error("This pairing code is invalid.");
  const digest = await crypto.subtle.digest("SHA-256", bytes(invite.host_key));
  if (base64(new Uint8Array(digest)) !== invite.host) throw new Error("The host identity does not match.");
  return invite;
}

async function keyStore(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const db = indexedDB.open("rill-identity", 1);
    db.onupgradeneeded = () => db.result.createObjectStore("keys");
    db.onsuccess = () => resolve(db.result);
    db.onerror = () => reject(db.error);
  });
}

async function identity(host: string, create: boolean): Promise<Identity & { restored: boolean }> {
  const db = await keyStore();
  try {
    const stored = await new Promise<Identity | undefined>((resolve, reject) => {
      const request = db.transaction("keys").objectStore("keys").get(host);
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    if (stored) return { ...stored, restored: true };
    if (!create) throw new Error("This device key is missing. Pair this PC again.");
    const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]);
    const public_key = base64(new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey)));
    const created = { key: pair.privateKey, public_key };
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction("keys", "readwrite");
      tx.objectStore("keys").put(created, host);
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error);
    });
    return { ...created, restored: false };
  } finally {
    db.close();
  }
}

export async function forgetIdentity(host: string): Promise<void> {
  const db = await keyStore();
  try {
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction("keys", "readwrite");
      tx.objectStore("keys").delete(host);
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error);
    });
  } finally {
    db.close();
  }
}

async function exchange<T>(host: Remote, route: Route, envelope: Envelope): Promise<T> {
  if (!routeAllowed(route)) throw new Error("Invalid connection address.");
  const reply = isTauri()
    ? await invoke<Reply>("exchange_host", { host: host.host, route, envelope })
    : await browserRequest(host, route, envelope);
  const key = await crypto.subtle.importKey("raw", bytes(host.host_key), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
  const sign = ["rill/1/reply", host.host, envelope.action, envelope.nonce, reply.data].join("\n");
  if (!await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, bytes(reply.proof), encoder.encode(sign))) {
    throw new Error("The host identity could not be verified.");
  }
  return JSON.parse(decoder.decode(bytes(reply.data))) as T;
}

async function browserRequest(host: Remote, route: Route, envelope: Envelope): Promise<Reply> {
  const response = await fetch(route.base.replace(/\/$/, "") + "/v1/host/" + host.host, {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(envelope),
    cache: "no-store", redirect: "error", credentials: "omit", signal: AbortSignal.timeout(13_000),
  });
  if (!response.ok) {
    const reason = await response.json().catch(() => ({}));
    throw new Error(typeof reason.error === "string" ? reason.error : "The host could not be reached.");
  }
  return await response.json() as Reply;
}

async function challenge(host: Remote, route: Route, key: Identity): Promise<string> {
  const nonce = base64(crypto.getRandomValues(new Uint8Array(24)));
  const reply = await exchange<{ challenge: string }>(host, route,
    { action: "challenge", nonce, public_key: key.public_key, data: "", proof: "" });
  return reply.challenge;
}

async function signed<T>(host: Remote, route: Route, action: string, nonce: string, key: Identity, payload: object, inviteKey?: Uint8Array<ArrayBuffer>): Promise<T> {
  const data = base64(encoder.encode(JSON.stringify(payload)));
  const input = encoder.encode(["rill/1/request", host.host, action, nonce, key.public_key, data].join("\n"));
  const proof = inviteKey
    ? await crypto.subtle.sign("HMAC", await crypto.subtle.importKey("raw", inviteKey, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]), input)
    : await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, key.key, input);
  return exchange(host, route, { action, nonce, public_key: key.public_key, data, proof: base64(new Uint8Array(proof)) });
}

export async function pair(invite: Invitation, label: string): Promise<Remote> {
  const key = await identity(invite.host, true);
  const { route, nonce } = await Promise.any(invite.routes.map(async route => ({ route, nonce: await challenge(invite, route, key) })))
    .catch(() => { throw new Error("The PC is unreachable on the addresses in this code."); });
  if (key.restored) {
    const grant = await signed<{ role: Role }>(invite, route, "device", nonce, key, {}).catch(() => null);
    if (grant) {
      if (grant.role !== invite.role) throw new Error("This PC is already paired with a different permission.");
      return pairedRemote(invite);
    }
  }
  const secret = bytes(invite.code);
  const invite_id = base64(new Uint8Array(await crypto.subtle.digest("SHA-256", secret)));
  const pairNonce = key.restored ? await challenge(invite, route, key) : nonce;
  const grant = await signed<{ role: Role }>(invite, route, "pair", pairNonce, key, { label, invite_id }, secret);
  if (grant.role !== invite.role) throw new Error("The host granted a different permission.");
  return pairedRemote(invite);
}

function pairedRemote({ host, host_key, label, routes, role }: Invitation): Remote {
  return { host, host_key, label, routes, role };
}
export async function request<T>(host: Remote, route: Route, action: string, data: object): Promise<T> {
  const key = await identity(host.host, false);
  const nonce = await challenge(host, route, key);
  return signed(host, route, action, nonce, key, data);
}
import { invoke, isTauri } from "@tauri-apps/api/core";

