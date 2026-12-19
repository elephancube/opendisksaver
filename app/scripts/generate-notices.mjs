// Generates THIRD_PARTY_NOTICES.md at the repo root: the hand-written part
// (notices-static.md) plus the license texts of the Rust crates (cargo-about, Windows x64,
// normal dependencies only) and of the npm packages bundled into the frontend.
//
//   node scripts/generate-notices.mjs           write the file
//   node scripts/generate-notices.mjs --check   fail if the committed file is out of date
//
// Needs `cargo install cargo-about --locked --features cli` and an installed pnpm tree.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isAllowed } from './check-npm-licenses.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const appDir = path.resolve(here, '..');
const repoRoot = path.resolve(appDir, '..');
const OUTPUT = path.join(repoRoot, 'THIRD_PARTY_NOTICES.md');

/**
 * devDependencies whose runtime code vite bundles into the shipped frontend, with the packages
 * of theirs that end up in the bundle (svelte's compiler and server-side dependencies do not).
 * Everything else in devDependencies is a build or test tool and is not distributed.
 */
export const BUNDLED_DEV_DEPENDENCIES = { svelte: ['esm-env', 'clsx'] };

const NOTICE_FILE = /^(notice|patents)(\.|-|_|$)/i;
const LICENSE_FILE = /^(licen[cs]e|copying)([._-].*)?$/i;

/**
 * npm packages that ship no license text, mapped to the Rust crate of the same repository whose
 * license texts (collected by cargo-about) are used instead.
 */
export const NPM_LICENSE_FROM_CRATE = { '@tauri-apps/plugin-opener': 'tauri-plugin-opener' };

export function normalizeEol(text) {
  return text.replace(/\r\n?/g, '\n');
}

/** Fence longer than any backtick run in the text, so license text cannot close it. */
export function fence(text) {
  const runs = text.match(/`+/g) ?? [];
  const n = Math.max(3, ...runs.map((r) => r.length + 1));
  const bar = '`'.repeat(n);
  return `${bar}\n${text.replace(/\n+$/, '')}\n${bar}`;
}

const byName = (a, b) =>
  a.name < b.name
    ? -1
    : a.name > b.name
      ? 1
      : a.version < b.version
        ? -1
        : a.version > b.version
          ? 1
          : 0;

function crateRef(c) {
  const links = [`https://crates.io/crates/${c.name}/${c.version}`];
  if (c.repository && !c.repository.includes('crates.io')) links.unshift(c.repository);
  return `${c.name} ${c.version} (${links.join(', ')})`;
}

/**
 * Renders the Rust section from `cargo about generate --format json` output.
 * `readNotices(crate)` returns `[{file, text}]` for NOTICE-like files shipped in the crate.
 */
export function renderRust(about, readNotices = () => []) {
  const crates = about.crates
    .map((c) => c.package)
    .filter((p) => p.source !== null)
    .map((p) => ({
      name: p.name,
      version: p.version,
      license: p.license,
      repository: p.repository,
      manifest: p.manifest_path,
    }))
    .sort(byName);

  const entries = about.licenses
    .map((l) => ({
      id: l.id,
      name: l.name,
      text: normalizeEol(l.text),
      used: l.used_by
        .map((u) => u.crate)
        .filter((c) => c.source !== null)
        .map((c) => ({ name: c.name, version: c.version, repository: c.repository }))
        .sort(byName),
    }))
    .filter((e) => e.used.length > 0)
    .sort((a, b) =>
      a.id !== b.id ? (a.id < b.id ? -1 : 1) : a.used[0].name < b.used[0].name ? -1 : 1,
    );

  const out = [];
  out.push(`## Rust crates (${crates.length})`);
  out.push(
    'Linked into `opendisksaver.exe` and `ods-mft-helper.exe` (Windows x64). Crates offered under ' +
      'several licenses are reproduced under the license text(s) collected by cargo-about; the ' +
      'full SPDX expression of each crate is listed in the index below.',
  );
  out.push('### Crate index');
  out.push(crates.map((c) => `- ${c.name} ${c.version}: ${c.license}`).join('\n'));

  const mpl = crates.filter((c) => /\bMPL-2\.0\b/.test(c.license) && !/\bOR\b/.test(c.license));
  if (mpl.length > 0) {
    out.push('### Source code of MPL-2.0 components');
    out.push(
      'The following crates are licensed under the Mozilla Public License 2.0 and are used ' +
        'unmodified. Their complete source code is available from the given locations ' +
        '(the crates.io source archive is `https://static.crates.io/crates/<name>/<name>-<version>.crate`). ' +
        'The license text is reproduced below.',
    );
    out.push(
      mpl
        .map(
          (c) =>
            `- ${c.name} ${c.version}: https://static.crates.io/crates/${c.name}/${c.name}-${c.version}.crate` +
            (c.repository ? ` (${c.repository})` : ''),
        )
        .join('\n'),
    );
  }

  const notices = [];
  for (const c of crates) {
    for (const n of readNotices(c)) notices.push({ crate: c, ...n, text: normalizeEol(n.text) });
  }
  if (notices.length > 0) {
    out.push('### Notice files shipped by crates');
    for (const n of notices) {
      out.push(`#### ${n.crate.name} ${n.crate.version}: ${n.file}`);
      out.push(fence(n.text));
    }
  }

  out.push('### License texts');
  for (const e of entries) {
    out.push(`#### ${e.name} (${e.id})`);
    out.push(`Used by: ${e.used.map(crateRef).join('; ')}`);
    out.push(fence(e.text));
  }
  return out.join('\n\n');
}

/** Renders the npm section from `[{name, version, license, text, homepage}]`. */
export function renderNpm(pkgs) {
  const sorted = [...pkgs].sort(byName);
  const out = [];
  out.push(`## npm packages (${sorted.length})`);
  out.push(
    'Bundled into the user interface (runtime code only; build and test tools are not distributed).',
  );
  for (const p of sorted) {
    out.push(`### ${p.name} ${p.version} (${p.license})`);
    if (p.homepage) out.push(p.homepage);
    out.push(fence(normalizeEol(p.text)));
  }
  return out.join('\n\n');
}

export function assemble(staticPart, rustPart, npmPart) {
  return `${normalizeEol(staticPart).replace(/\n+$/, '')}\n\n${rustPart}\n\n${npmPart}\n`;
}

// ---- file system / process parts -------------------------------------------------------------

function readJson(file) {
  return JSON.parse(fs.readFileSync(file, 'utf8'));
}

/** Finds `<name>/package.json` the way node does, starting from a package directory. */
function resolveDependency(fromDir, name) {
  let dir = fromDir;
  for (;;) {
    const candidate = path.join(dir, 'node_modules', ...name.split('/'));
    if (fs.existsSync(path.join(candidate, 'package.json'))) return fs.realpathSync(candidate);
    const parent = path.dirname(dir);
    if (parent === dir) throw new Error(`cannot resolve ${name} from ${fromDir}`);
    dir = parent;
  }
}

function licenseOf(pkg) {
  const l =
    pkg.license ??
    (Array.isArray(pkg.licenses) ? pkg.licenses.map((x) => x.type).join(' OR ') : '');
  return typeof l === 'object' ? l.type : String(l);
}

/** Production dependencies of the app plus bundled dev dependencies, with transitive closure. */
export function collectNpm(dir = appDir, crateLicenseText = () => undefined) {
  const root = readJson(path.join(dir, 'package.json'));
  const roots = [...Object.keys(root.dependencies ?? {}), ...Object.keys(BUNDLED_DEV_DEPENDENCIES)];
  const seen = new Map();
  const queue = roots.map((name) => ({ name, from: dir }));
  while (queue.length > 0) {
    const { name, from } = queue.shift();
    const pkgDir = resolveDependency(from, name);
    const pkg = readJson(path.join(pkgDir, 'package.json'));
    const key = `${pkg.name}@${pkg.version}`;
    if (seen.has(key)) continue;
    const license = licenseOf(pkg);
    if (!isAllowed(license)) throw new Error(`${key}: license "${license}" is not allowed`);
    const files = fs
      .readdirSync(pkgDir)
      .filter(
        (f) =>
          LICENSE_FILE.test(f) && !/\.spdx$/i.test(f) && fs.statSync(path.join(pkgDir, f)).isFile(),
      )
      .sort();
    let text;
    if (files.length === 1) text = fs.readFileSync(path.join(pkgDir, files[0]), 'utf8');
    else if (files.length > 1)
      text = files
        .map((f) => `${f}\n\n${fs.readFileSync(path.join(pkgDir, f), 'utf8')}`)
        .join('\n\n----------\n\n');
    else {
      text = crateLicenseText(pkg.name);
      if (!text) throw new Error(`${key}: no license file found in ${pkgDir}`);
    }
    seen.set(key, {
      name: pkg.name,
      version: pkg.version,
      license,
      homepage:
        pkg.homepage ?? (typeof pkg.repository === 'string' ? pkg.repository : pkg.repository?.url),
      text,
    });
    const deps = BUNDLED_DEV_DEPENDENCIES[pkg.name] ?? Object.keys(pkg.dependencies ?? {});
    for (const dep of deps) queue.push({ name: dep, from: pkgDir });
  }
  return [...seen.values()];
}

function runCargoAbout() {
  // Through a file: cargo-about refuses to write to a redirected stdout under PowerShell (CI).
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ods-notices-'));
  try {
    const out = path.join(dir, 'about.json');
    execFileSync(
      'cargo',
      ['about', 'generate', '--workspace', '--format', 'json', '--locked', '-o', out],
      { cwd: repoRoot, stdio: ['ignore', 'inherit', 'inherit'] },
    );
    return JSON.parse(fs.readFileSync(out, 'utf8'));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** License texts that cargo-about collected for one crate, joined. */
export function crateLicenseText(about, crateName) {
  if (!crateName) return undefined;
  const texts = about.licenses
    .filter((l) => l.used_by.some((u) => u.crate.name === crateName))
    .map((l) => `${l.name}\n\n${l.text}`);
  return texts.length > 0 ? texts.join('\n\n----------\n\n') : undefined;
}

function readCrateNotices(c) {
  const dir = path.dirname(c.manifest);
  return fs
    .readdirSync(dir)
    .filter((f) => NOTICE_FILE.test(f) && fs.statSync(path.join(dir, f)).isFile())
    .sort()
    .map((file) => ({ file, text: fs.readFileSync(path.join(dir, file), 'utf8') }));
}

export function generate() {
  const staticPart = fs.readFileSync(path.join(here, 'notices-static.md'), 'utf8');
  const about = runCargoAbout();
  const npm = collectNpm(appDir, (name) => crateLicenseText(about, NPM_LICENSE_FROM_CRATE[name]));
  return {
    text: assemble(staticPart, renderRust(about, readCrateNotices), renderNpm(npm)),
    crates: about.crates.filter((c) => c.package.source !== null).length,
    npm: npm.length,
  };
}

function main() {
  const { text, crates, npm } = generate();
  if (process.argv.includes('--check')) {
    const current = fs.existsSync(OUTPUT) ? normalizeEol(fs.readFileSync(OUTPUT, 'utf8')) : '';
    if (current !== text) {
      console.error(
        'THIRD_PARTY_NOTICES.md is out of date. Run `pnpm notices` and commit the result.',
      );
      process.exit(1);
    }
    console.log(`notices: up to date (${crates} crates, ${npm} npm packages)`);
    return;
  }
  fs.writeFileSync(OUTPUT, text);
  console.log(`notices: wrote THIRD_PARTY_NOTICES.md (${crates} crates, ${npm} npm packages)`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
