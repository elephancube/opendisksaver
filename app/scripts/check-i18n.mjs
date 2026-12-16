// Verifies that en.json and ja.json define the same keys with the same
// placeholders and no empty strings.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const PLACEHOLDER = /\{(\w+)\}/g;

function placeholders(text) {
  return [...new Set([...text.matchAll(PLACEHOLDER)].map((m) => m[1]))].sort();
}

/**
 * Checks two flat message maps. Returns a list of human-readable problems
 * (empty when everything is consistent).
 */
export function checkI18n(en, ja) {
  const errors = [];
  for (const [name, map] of [
    ['en', en],
    ['ja', ja],
  ]) {
    for (const [key, value] of Object.entries(map)) {
      if (typeof value !== 'string' || value.trim() === '') {
        errors.push(`${name}: empty or non-string value for "${key}"`);
      }
    }
  }
  for (const key of Object.keys(en)) {
    if (!(key in ja)) errors.push(`ja: missing key "${key}" (present in en)`);
  }
  for (const key of Object.keys(ja)) {
    if (!(key in en)) errors.push(`en: missing key "${key}" (present in ja)`);
  }
  for (const key of Object.keys(en)) {
    if (!(key in ja) || typeof en[key] !== 'string' || typeof ja[key] !== 'string') continue;
    const a = placeholders(en[key]).join(',');
    const b = placeholders(ja[key]).join(',');
    if (a !== b) {
      errors.push(`placeholder mismatch for "${key}": en {${a}} vs ja {${b}}`);
    }
  }
  return errors;
}

function main() {
  const load = (name) =>
    JSON.parse(
      readFileSync(new URL(`../src/lib/i18n/locales/${name}.json`, import.meta.url), 'utf8'),
    );
  const errors = checkI18n(load('en'), load('ja'));
  if (errors.length > 0) {
    console.error('check-i18n failed:');
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log('check-i18n: OK');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
