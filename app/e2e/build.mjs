// Builds the debug app with the frontend embedded (no dev server) into target/e2e, so a running
// dev build in target/debug is never overwritten. The MFT helper is not needed by the test.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const appDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = path.resolve(appDir, '..');
const tmp = path.join(appDir, 'e2e', '.tmp');
fs.mkdirSync(tmp, { recursive: true });
const config = path.join(tmp, 'tauri.e2e.conf.json');
// Overrides the release-only helper build; the frontend is still built and embedded.
fs.writeFileSync(config, JSON.stringify({ build: { beforeBuildCommand: 'pnpm build' } }));
const r = spawnSync(
  'pnpm',
  ['tauri', 'build', '--debug', '--no-bundle', '--config', JSON.stringify(config)],
  {
    cwd: appDir,
    stdio: 'inherit',
    shell: true,
    env: { ...process.env, CARGO_TARGET_DIR: path.join(repoRoot, 'target', 'e2e') },
  },
);
process.exit(r.status ?? 1);
