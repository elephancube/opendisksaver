// WebdriverIO (Mocha) config for the Tauri end-to-end test.
//
// The launcher process (onPrepare/onComplete) owns everything with side effects: the temp
// profile, the scratch volume with the fixture, and `tauri-driver`. The app it starts sees only
// that profile (APPDATA, LOCALAPPDATA, WebView2 data) and a dry-run-only settings file.
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createFixtureVolume, createProfile, makeBaseDir } from './lib/sandbox.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '..', '..');
const DRIVER_PORT = 4444;

export function appPath() {
  return (
    process.env.ODS_E2E_APP ?? path.join(repoRoot, 'target', 'e2e', 'debug', 'opendisksaver.exe')
  );
}

function edgeDriverPath() {
  const candidates = [
    process.env.ODS_E2E_EDGEDRIVER,
    // GitHub's Windows runners set EDGEWEBDRIVER to the folder holding msedgedriver.exe.
    process.env.EDGEWEBDRIVER && path.join(process.env.EDGEWEBDRIVER, 'msedgedriver.exe'),
    path.join(here, '.drivers', 'edgedriver', 'msedgedriver.exe'),
  ].filter(Boolean);
  const found = candidates.find((c) => fs.existsSync(c));
  if (!found) {
    throw new Error(
      'msedgedriver.exe not found. It must match the installed WebView2 runtime: download it ' +
        'from https://msedgedriver.microsoft.com/<version>/edgedriver_win64.zip into ' +
        'app/e2e/.drivers/edgedriver (gitignored) or set ODS_E2E_EDGEDRIVER.',
    );
  }
  return found;
}

function appIsRunning() {
  const r = spawnSync('tasklist', ['/FI', 'IMAGENAME eq opendisksaver.exe', '/NH'], {
    encoding: 'utf8',
  });
  return /opendisksaver\.exe/i.test(r.stdout ?? '');
}

function waitForPort(port, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const s = net.connect(port, '127.0.0.1');
      s.once('connect', () => {
        s.destroy();
        resolve();
      });
      s.once('error', () => {
        s.destroy();
        if (Date.now() > deadline) reject(new Error(`tauri-driver did not listen on ${port}`));
        else setTimeout(attempt, 200);
      });
    };
    attempt();
  });
}

let driver = null;
let profile = null;
let volume = null;

export const config = {
  runner: 'local',
  specs: [path.join(here, 'test', '*.e2e.mjs').replaceAll('\\', '/')],
  maxInstances: 1,
  hostname: '127.0.0.1',
  port: DRIVER_PORT,
  path: '/',
  capabilities: [{ 'tauri:options': { application: appPath() } }],
  framework: 'mocha',
  reporters: ['spec'],
  logLevel: 'warn',
  mochaOpts: { ui: 'bdd', timeout: 240_000, bail: true },

  async onPrepare() {
    // wdio only logs a failing hook and still starts the workers: stop for good instead.
    try {
      await prepare();
    } catch (e) {
      console.error(`e2e setup failed: ${e.message}`);
      cleanup();
      process.exit(1);
    }
  },

  onComplete: cleanup,
};

async function prepare() {
  const app = appPath();
  if (!fs.existsSync(app)) throw new Error(`App not built: ${app} (run "pnpm e2e:build")`);
  if (appIsRunning()) {
    // Single instance per user: a second launch would exit and focus the running one.
    throw new Error('opendisksaver.exe is already running; close it before the e2e test.');
  }
  const base = makeBaseDir();
  profile = createProfile(base);
  volume = createFixtureVolume(base);
  process.env.ODS_E2E_MOUNT = volume.mount;
  process.env.ODS_E2E_FIXTURE = volume.fixture;

  driver = spawn('tauri-driver', ['--native-driver', edgeDriverPath()], {
    env: { ...process.env, ...profile.env },
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  driver.once('error', (e) => console.error(`tauri-driver: ${e.message}`));
  await waitForPort(DRIVER_PORT, 20_000);
}

function cleanup() {
  // Only the process tree started above, by PID.
  if (driver?.pid) spawnSync('taskkill', ['/PID', String(driver.pid), '/T', '/F']);
  driver = null;
  volume?.cleanup();
  volume = null;
  if (profile) fs.rmSync(profile.root, { recursive: true, force: true });
  profile = null;
}
