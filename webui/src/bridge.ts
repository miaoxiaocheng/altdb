/**
 * Transport abstraction for the WebUI.
 *
 * The same UI runs in two hosting modes:
 * - KernelSU Manager WebView: provides the `kernelsu` bridge whose `exec`
 *   runs the altdb CLI as root.
 * - Local HTTP server (Magisk / APatch): the UI is served from
 *   `http://127.0.0.1:8927` and talks to `/api/*`, which the bundled Rust
 *   server forwards to the daemon's control socket.
 *
 * `rpc` picks the transport at runtime so neither mode needs a separate build.
 */

type ExecResult = { stdout: string; errno: number };

interface KernelSUBridge {
  exec(command: string): Promise<ExecResult>;
}

function kernelsuBridge(): KernelSUBridge | null {
  // Detect the manager WebView. The bridge is injected as a global before the
  // bundle runs; importing the npm shim would throw outside the manager.
  const globalAny = globalThis as unknown as { kernelsu?: KernelSUBridge };
  if (globalAny.kernelsu && typeof globalAny.kernelsu.exec === 'function') {
    return globalAny.kernelsu;
  }
  return null;
}

function encodeBase64Url(request: object): string {
  const json = JSON.stringify(request);
  const bytes = new TextEncoder().encode(json);
  return btoa(Array.from(bytes, (byte) => String.fromCharCode(byte)).join(''))
    .replaceAll('+', '-')
    .replaceAll('/', '_')
    .replace(/=+$/, '');
}

/**
 * Base URL of the module's own HTTP server.
 *
 * When the page is served by that server (a browser on the device, or
 * `adb forward`), a relative path is correct. A root manager can also host the
 * page itself — Magisk shows `webroot/index.html` in its own WebView, whose
 * origin is file:// or a custom scheme — and there a relative `/api/request`
 * resolves to the WebView's origin and fails before it ever reaches us. Probe
 * once for the server and cache the result.
 */
let apiBase: string | undefined;

async function resolveApiBase(): Promise<string> {
  if (apiBase !== undefined) return apiBase;
  const candidates = [location.origin, 'http://127.0.0.1:8927'];
  for (const base of candidates) {
    if (!base || base === 'null' || base.startsWith('file:')) continue;
    try {
      const probe = await fetch(`${base}/api/health`, { cache: 'no-store' });
      if (probe.ok) {
        apiBase = base;
        return base;
      }
    } catch {
      /* Try the next candidate. */
    }
  }
  // Nothing answered: keep the relative path so the error names the page's own
  // origin rather than an address that was never reachable.
  apiBase = '';
  return '';
}

async function httpRpc<T>(request: object): Promise<{ ok: boolean; data?: T; error?: string }> {
  // Abort rather than hang forever: a stalled socket otherwise leaves the
  // poll loop waiting and the page frozen on its first render.
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 15000);
  const base = await resolveApiBase();
  let response: Response;
  try {
    response = await fetch(`${base}/api/request`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(request),
      signal: controller.signal,
    });
  } finally {
    clearTimeout(timer);
  }
  if (!response.ok) throw new Error(`http_${response.status}`);
  const reply = (await response.json()) as { ok: boolean; data?: T; error?: string };
  if (!reply || typeof reply.ok !== 'boolean') throw new Error('invalid_reply');
  return reply;
}

/** Error carrying a notice key so the UI can render a localized message. */
export class BridgeError extends Error {
  constructor(readonly key: string) {
    super(key);
  }
}

/** Send a control request and return the daemon reply. */
export async function rpc<T>(request: object): Promise<T> {
  const bridge = kernelsuBridge();
  if (bridge) {
    // Only a fixed binary and a base64url alphabet enter the shell command.
    const encoded = encodeBase64Url(request);
    if (!/^[A-Za-z0-9_-]+$/.test(encoded)) throw new BridgeError('encoding_failed');
    const result = await bridge.exec(
      `/data/adb/modules/altdb/bin/altdb ctl --request '${encoded}'`,
    );
    if (!result.stdout.trim()) throw new BridgeError('no_service');
    let reply: { ok: boolean; data?: T; error?: string };
    try {
      reply = JSON.parse(result.stdout);
    } catch {
      throw new BridgeError('invalid_reply');
    }
    if (!reply || typeof reply.ok !== 'boolean') throw new BridgeError('invalid_reply');
    if (!reply.ok || result.errno !== 0) {
      if (reply.error) throw new Error(reply.error);
      throw new BridgeError('failed');
    }
    return reply.data as T;
  }
  const reply = await httpRpc<T>(request);
  if (!reply.ok) {
    if (reply.error) throw new Error(reply.error);
    throw new BridgeError('failed');
  }
  return reply.data as T;
}
