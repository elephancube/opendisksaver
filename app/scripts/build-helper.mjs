// Builds the elevated MFT helper (`ods-mft-helper.exe`) into the workspace target directory,
// next to `opendisksaver.exe`, where `ods_win::mft_pipe::default_helper_path()` looks for it.
//
// Run by Tauri's `beforeDevCommand` (debug) and `beforeBuildCommand` (`--release`), and
// usable by hand: `pnpm build:helper [--debug | --release]` (default: debug).
// (Tauri's TAURI_ENV_DEBUG is not reliably set for `pnpm` hooks, so the profile is explicit.)
//
// The cargo build of the app crate does not depend on the helper, so without this step a
// `tauri dev` run would start without it and fall back to the standard scan.
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

export function helperArgs(argv) {
  const args = ['build', '-p', 'ods-mft-helper'];
  if (argv.includes('--release')) args.push('--release');
  return args;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = helperArgs(process.argv.slice(2));
  console.log(`cargo ${args.join(' ')}`);
  const r = spawnSync('cargo', args, { cwd: root, stdio: 'inherit' });
  process.exit(r.status ?? 1);
}
