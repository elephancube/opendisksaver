import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { ALLOWED } from './check-npm-licenses.mjs';
import {
  assemble,
  collectNpm,
  crateLicenseText,
  fence,
  normalizeEol,
  renderNpm,
  renderRust,
} from './generate-notices.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

function tomlList(file, key) {
  const text = fs.readFileSync(path.join(root, file), 'utf8');
  const m = new RegExp(`^${key}\\s*=\\s*\\[([^\\]]*)\\]`, 'm').exec(text);
  return [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]);
}

describe('license lists agree', () => {
  it('about.toml accepted == deny.toml licenses.allow == npm allow list', () => {
    const about = tomlList('about.toml', 'accepted').sort();
    expect(about).toEqual(tomlList('deny.toml', 'allow').sort());
    expect(about).toEqual([...ALLOWED].sort());
  });
});

describe('fence', () => {
  it('uses a longer fence than any backtick run in the text', () => {
    expect(fence('plain\n')).toBe('```\nplain\n```');
    expect(fence('a ``` b')).toBe('````\na ``` b\n````');
  });
});

const crate = (name, version, extra = {}) => ({
  name,
  version,
  source: 'registry+https://github.com/rust-lang/crates.io-index',
  repository: `https://example.com/${name}`,
  license: 'MIT',
  manifest_path: `/x/${name}/Cargo.toml`,
  ...extra,
});

describe('renderRust', () => {
  const about = {
    crates: [
      { package: crate('zeta', '1.0.0') },
      { package: crate('alpha', '2.0.0', { license: 'MPL-2.0' }) },
      { package: crate('ods-core', '0.1.0', { source: null }) },
    ],
    licenses: [
      {
        id: 'MIT',
        name: 'MIT License',
        text: 'MIT text\r\n',
        used_by: [
          { crate: crate('zeta', '1.0.0') },
          { crate: crate('ods-core', '0.1.0', { source: null }) },
        ],
      },
      {
        id: 'MPL-2.0',
        name: 'Mozilla Public License 2.0',
        text: 'MPL text',
        used_by: [{ crate: crate('alpha', '2.0.0', { license: 'MPL-2.0' }) }],
      },
    ],
  };
  const out = renderRust(about, (c) =>
    c.name === 'zeta' ? [{ file: 'NOTICE', text: 'zeta notice' }] : [],
  );
  it('excludes workspace crates and counts the rest', () => {
    expect(out).toContain('## Rust crates (2)');
    expect(out).not.toContain('ods-core');
  });
  it('points MPL-2.0 crates to their source', () => {
    expect(out).toContain('https://static.crates.io/crates/alpha/alpha-2.0.0.crate');
  });
  it('includes license texts, normalised, and NOTICE files', () => {
    expect(out).toContain('MIT text\n```');
    expect(out).toContain('MPL text');
    expect(out).toContain('#### zeta 1.0.0: NOTICE');
    expect(out).toContain('zeta notice');
  });
  it('is deterministic', () => {
    expect(renderRust(about, () => [])).toBe(renderRust(structuredClone(about), () => []));
  });
});

describe('renderNpm / assemble', () => {
  it('lists packages sorted with their text', () => {
    const out = renderNpm([
      { name: 'b', version: '1.0.0', license: 'MIT', text: 'B text' },
      { name: 'a', version: '1.0.0', license: 'ISC', text: 'A text', homepage: 'https://a' },
    ]);
    expect(out).toContain('## npm packages (2)');
    expect(out.indexOf('### a 1.0.0')).toBeLessThan(out.indexOf('### b 1.0.0'));
    expect(out).toContain('https://a');
  });
  it('joins the parts with a single trailing newline', () => {
    expect(assemble('static\n\n', 'rust', 'npm')).toBe('static\n\nrust\n\nnpm\n');
    expect(normalizeEol('a\r\nb')).toBe('a\nb');
  });
});

describe('crateLicenseText', () => {
  it('joins the texts used by the crate and handles unknown crates', () => {
    const about = {
      licenses: [{ name: 'MIT License', text: 'T', used_by: [{ crate: { name: 'x' } }] }],
    };
    expect(crateLicenseText(about, 'x')).toBe('MIT License\n\nT');
    expect(crateLicenseText(about, 'y')).toBeUndefined();
    expect(crateLicenseText(about, undefined)).toBeUndefined();
  });
});

describe('collectNpm', () => {
  function pkg(dir, name, json, files = {}) {
    const d = path.join(dir, 'node_modules', ...name.split('/'));
    fs.mkdirSync(d, { recursive: true });
    fs.writeFileSync(
      path.join(d, 'package.json'),
      JSON.stringify({ name, version: '1.0.0', ...json }),
    );
    for (const [f, t] of Object.entries(files)) fs.writeFileSync(path.join(d, f), t);
  }
  it('collects prod deps, the bundled svelte runtime and falls back to crate text', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'notices-'));
    try {
      fs.writeFileSync(
        path.join(dir, 'package.json'),
        JSON.stringify({
          dependencies: { a: '1', '@tauri-apps/plugin-opener': '1' },
          devDependencies: { svelte: '5', vite: '1' },
        }),
      );
      pkg(dir, 'a', { license: 'MIT', dependencies: { c: '1' } }, { LICENSE: 'A text' });
      pkg(dir, 'c', { license: 'ISC' }, { 'LICENSE-MIT': 'C mit', 'LICENSE-ISC': 'C isc' });
      pkg(
        dir,
        '@tauri-apps/plugin-opener',
        { license: 'MIT OR Apache-2.0' },
        { 'LICENSE.spdx': 'spdx' },
      );
      pkg(
        dir,
        'svelte',
        { license: 'MIT', dependencies: { acorn: '1', clsx: '1' } },
        { 'LICENSE.md': 'S' },
      );
      pkg(dir, 'clsx', { license: 'MIT' }, { LICENSE: 'clsx' });
      pkg(dir, 'esm-env', { license: 'MIT' }, { LICENSE: 'env' });
      pkg(dir, 'vite', { license: 'MIT' }, { LICENSE: 'vite' });
      const got = collectNpm(dir, (n) =>
        n === '@tauri-apps/plugin-opener' ? 'crate text' : undefined,
      );
      expect(got.map((p) => p.name).sort()).toEqual([
        '@tauri-apps/plugin-opener',
        'a',
        'c',
        'clsx',
        'esm-env',
        'svelte',
      ]);
      expect(got.find((p) => p.name === 'c').text).toContain('C isc');
      expect(got.find((p) => p.name === 'c').text).toContain('C mit');
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
  it('rejects disallowed licenses', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'notices-'));
    try {
      fs.writeFileSync(
        path.join(dir, 'package.json'),
        JSON.stringify({ dependencies: { g: '1' } }),
      );
      pkg(dir, 'g', { license: 'GPL-3.0-only' }, { LICENSE: 'x' });
      expect(() => collectNpm(dir, () => undefined)).toThrow(/not allowed/);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});
