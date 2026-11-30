import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');

function policy(): string {
  const meta = html.match(
    /<meta\s+http-equiv="Content-Security-Policy"\s+content="([^"]+)"/,
  );
  assert.ok(meta, 'index.html must declare a Content-Security-Policy');
  return meta[1];
}

function directive(name: string): string[] {
  const found = policy()
    .split(';')
    .map((part) => part.trim())
    .find((part) => part === name || part.startsWith(`${name} `));
  return found ? found.split(/\s+/).slice(1) : [];
}

test('the policy allows the WebUI to reach its own API', () => {
  // The page talks to /api/request over HTTP when a root manager does not
  // provide the KernelSU bridge. `connect-src 'none'` blocks that fetch in the
  // browser, so the server never sees the request and the UI can only report
  // a network error.
  const sources = directive('connect-src');
  assert.ok(sources.length > 0, 'connect-src must be declared');
  assert.ok(!sources.includes("'none'"), "connect-src 'none' blocks every API call");
  assert.ok(
    sources.includes("'self'") || sources.includes('http://127.0.0.1:*'),
    'connect-src must permit the module server',
  );
});

test('the policy keeps scripts and objects locked down', () => {
  assert.deepEqual(directive('script-src'), ["'self'"]);
  assert.deepEqual(directive('object-src'), ["'none'"]);
  assert.deepEqual(directive('base-uri'), ["'none'"]);
  assert.deepEqual(directive('default-src'), ["'self'"]);
});
