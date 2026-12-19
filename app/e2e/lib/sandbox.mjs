// Isolation for the end-to-end test: a temp profile for the app (settings, journal, logs,
// WebView2 data) and a scratch volume holding a small fixture folder.
//
// The app scans whole volumes only, so the fixture lives on its own volume: a small VHDX that
// is created, formatted and attached with `diskpart` (needs an elevated shell; the Windows CI
// runner is one), or an existing scratch drive named by ODS_E2E_DRIVE (e.g. `X:`). The system
// drive is refused either way. Nothing outside the temp profile and the fixture is touched.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

export const FIXTURE_DIR_NAME = 'ods-e2e-fixture';
export const FIXTURE_FILES = {
  'alpha.bin': 'a'.repeat(4096),
  'beta.bin': 'b'.repeat(8192),
  'sub/gamma.txt': 'gamma\n',
};

function isElevated() {
  return spawnSync('net', ['session'], { stdio: 'ignore' }).status === 0;
}

function freeDriveLetter() {
  for (const l of 'ZYXWVUTSRQPONMLKJIHGFED') {
    if (!fs.existsSync(`${l}:\\`)) return l;
  }
  throw new Error('no free drive letter');
}

function diskpart(script, dir) {
  const file = path.join(dir, `diskpart-${process.pid}.txt`);
  fs.writeFileSync(file, script);
  const r = spawnSync('diskpart', ['/s', file], { encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`diskpart failed:\n${script}\n${r.stdout}${r.stderr}`);
}

/** Writes the temp profile the app is started with (dry run ON, English UI). */
export function createProfile(baseDir) {
  const root = fs.mkdtempSync(path.join(baseDir, 'profile-'));
  const roaming = path.join(root, 'Roaming');
  const local = path.join(root, 'Local');
  const webview = path.join(root, 'WebView2');
  for (const d of [roaming, local, webview]) fs.mkdirSync(d, { recursive: true });
  const settingsDir = path.join(roaming, 'OpenDiskSaver');
  fs.mkdirSync(settingsDir);
  fs.writeFileSync(
    path.join(settingsDir, 'settings.json'),
    JSON.stringify({ schema_version: 1, language: 'en', dry_run: true }),
  );
  return {
    root,
    // The app reads APPDATA (settings) and LOCALAPPDATA (logs, journal); WebView2 keeps its
    // data in its own folder, which WEBVIEW2_USER_DATA_FOLDER overrides.
    env: {
      APPDATA: roaming,
      LOCALAPPDATA: local,
      WEBVIEW2_USER_DATA_FOLDER: webview,
    },
  };
}

function writeFixture(volumeRoot) {
  const dir = path.join(volumeRoot, FIXTURE_DIR_NAME);
  for (const [rel, text] of Object.entries(FIXTURE_FILES)) {
    const file = path.join(dir, ...rel.split('/'));
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, text);
  }
  return dir;
}

/**
 * Provides a scratch volume with the fixture folder. Returns the mount path (`X:\`), the
 * fixture folder and a `cleanup()` that removes only what this call created.
 */
export function createFixtureVolume(baseDir) {
  const systemDrive = (process.env.SystemDrive ?? 'C:').toUpperCase();
  const given = process.env.ODS_E2E_DRIVE?.trim().toUpperCase();
  if (given) {
    const m = /^([A-Z]):?\\?$/.exec(given);
    if (!m) throw new Error(`ODS_E2E_DRIVE must look like "X:", got "${given}"`);
    if (`${m[1]}:` === systemDrive) throw new Error('ODS_E2E_DRIVE must not be the system drive');
    const mount = `${m[1]}:\\`;
    if (!fs.existsSync(mount)) throw new Error(`ODS_E2E_DRIVE ${mount} does not exist`);
    const fixture = path.join(mount, FIXTURE_DIR_NAME);
    if (fs.existsSync(fixture)) throw new Error(`${fixture} already exists; remove it first`);
    writeFixture(mount);
    return {
      mount,
      fixture,
      cleanup: () => fs.rmSync(fixture, { recursive: true, force: true }),
    };
  }

  if (!isElevated()) {
    throw new Error(
      'The e2e test needs a scratch volume: run it from an elevated shell (it creates a small ' +
        'VHDX with diskpart) or set ODS_E2E_DRIVE to a non-system scratch drive such as "X:".',
    );
  }
  const dir = fs.mkdtempSync(path.join(baseDir, 'vhdx-'));
  const file = path.join(dir, 'ods-e2e.vhdx');
  const letter = freeDriveLetter();
  const detach = () => {
    try {
      diskpart(`select vdisk file="${file}"\ndetach vdisk\n`, dir);
    } catch (e) {
      console.error(`cleanup: ${e.message}`);
    }
  };
  try {
    diskpart(
      `create vdisk file="${file}" maximum=64 type=expandable\n` +
        `select vdisk file="${file}"\nattach vdisk\nconvert mbr\ncreate partition primary\n` +
        `format fs=ntfs quick label=ODSE2E\nassign letter=${letter}\n`,
      dir,
    );
    const mount = `${letter}:\\`;
    for (let i = 0; i < 50 && !fs.existsSync(mount); i++) {
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 200);
    }
    const fixture = writeFixture(mount);
    return {
      mount,
      fixture,
      cleanup: () => {
        detach();
        try {
          // Windows may hold the image file for a moment after detaching.
          fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
        } catch (e) {
          console.error(`cleanup: ${e.message}`);
        }
      },
    };
  } catch (e) {
    detach();
    fs.rmSync(dir, { recursive: true, force: true });
    throw e;
  }
}

export function makeBaseDir() {
  // TEMP may be an 8.3 path (`RUNNER~1`); use the long one everywhere.
  const base = path.join(fs.realpathSync.native(os.tmpdir()), `ods-e2e-${process.pid}`);
  fs.mkdirSync(base, { recursive: true });
  return base;
}
