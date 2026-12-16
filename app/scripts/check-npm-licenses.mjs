// Fails if any production npm dependency has a license outside the allow list.
// The allow list mirrors `licenses.allow` in the repo-root deny.toml.
import { execSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

export const ALLOWED = new Set([
  'MIT',
  'Apache-2.0',
  'Apache-2.0 WITH LLVM-exception',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'ISC',
  'Zlib',
  'CC0-1.0',
  'Unicode-3.0',
  'Unicode-DFS-2016',
  'BSL-1.0',
  'MPL-2.0',
]);

function tokenize(expr) {
  const tokens = [];
  const re = /\(|\)|[^\s()]+/g;
  let m;
  while ((m = re.exec(expr)) !== null) tokens.push(m[0]);
  return tokens;
}

/**
 * Evaluates an SPDX license expression against an allow set.
 * `A OR B` passes if any side passes; `A AND B` requires both;
 * `X WITH Y` is treated as a single license id; AND binds tighter than OR.
 */
export function isAllowed(expression, allowed = ALLOWED) {
  const tokens = tokenize(String(expression ?? ''));
  let pos = 0;
  const peek = () => tokens[pos];
  const upper = (t) => (t ?? '').toUpperCase();

  function parseOr() {
    let result = parseAnd();
    while (upper(peek()) === 'OR') {
      pos++;
      const rhs = parseAnd();
      result = result || rhs;
    }
    return result;
  }
  function parseAnd() {
    let result = parsePrimary();
    while (upper(peek()) === 'AND') {
      pos++;
      const rhs = parsePrimary();
      result = result && rhs;
    }
    return result;
  }
  function parsePrimary() {
    const t = peek();
    if (t === undefined) return false;
    if (t === '(') {
      pos++;
      const r = parseOr();
      if (peek() === ')') pos++;
      return r;
    }
    pos++;
    let id = t.replace(/\+$/, '');
    if (upper(peek()) === 'WITH') {
      pos++;
      id += ` WITH ${tokens[pos++] ?? ''}`;
    }
    return allowed.has(id);
  }

  if (tokens.length === 0) return false;
  const result = parseOr();
  return pos >= tokens.length ? result : false;
}

/** Flattens pnpm's `{ license: [pkg, ...] }` output into offending packages. */
export function findOffenders(report, allowed = ALLOWED) {
  const bad = [];
  for (const [license, pkgs] of Object.entries(report)) {
    if (isAllowed(license, allowed)) continue;
    for (const p of pkgs) bad.push({ name: p.name, versions: p.versions, license });
  }
  return bad;
}

function main() {
  const out = execSync('pnpm licenses list --json --prod', {
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
  });
  const report = JSON.parse(out);
  const bad = findOffenders(report);
  const total = Object.values(report).reduce((n, a) => n + a.length, 0);
  if (bad.length > 0) {
    console.error('Disallowed npm licenses found:');
    for (const b of bad) console.error(`  ${b.name}@${(b.versions ?? []).join(',')}: ${b.license}`);
    process.exit(1);
  }
  console.log(`check-npm-licenses: ${total} production packages OK`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
