// Collects the files of a release into target\release\dist and writes their checksums and the
// winget manifests. Run after `pnpm tauri build` and `pnpm build:portable`:
//
//   pnpm release:files                # version from tauri.conf.json
//   pnpm release:files --tag v0.1.0   # also fails unless the tag matches that version
//
// The winget manifests (target\release\winget) are not part of the release: they are submitted
// to microsoft/winget-pkgs by hand once the release is public.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { readVersion, zipName } from './build-portable.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const REPO = 'https://github.com/elephancube/opendisksaver';
const PACKAGE_ID = 'Elephancube.OpenDiskSaver';
const MANIFEST_VERSION = '1.28.0';

export function setupName(version) {
  return `OpenDiskSaver_${version}_x64-setup.exe`;
}

export function sha256(data) {
  return createHash('sha256').update(data).digest('hex');
}

/** `SHA256SUMS.txt` in the format `sha256sum -c` reads. `files`: [{ name, data }]. */
export function checksums(files) {
  return files.map((f) => `${sha256(f.data)}  ${f.name}\n`).join('');
}

/** Throws unless `tag` is `v<version>`. */
export function checkTag(tag, version) {
  if (tag !== `v${version}`) {
    throw new Error(`tag ${tag} does not match version ${version} in tauri.conf.json`);
  }
}

/** The three winget manifest files for the installer: { file name: content }. */
export function wingetManifests(version, installerSha256) {
  const head = (type) =>
    `# yaml-language-server: $schema=https://aka.ms/winget-manifest.${type}.${MANIFEST_VERSION}.schema.json\n\n` +
    `PackageIdentifier: ${PACKAGE_ID}\nPackageVersion: ${version}\n`;
  const tail = (type) => `ManifestType: ${type}\nManifestVersion: ${MANIFEST_VERSION}\n`;
  const locale = (lang, description) =>
    `PackageLocale: ${lang}\n` +
    'Publisher: Elephancube\n' +
    'PublisherUrl: https://github.com/elephancube\n' +
    `PublisherSupportUrl: ${REPO}/issues\n` +
    'PackageName: OpenDiskSaver\n' +
    `PackageUrl: ${REPO}\n` +
    'License: MIT\n' +
    `LicenseUrl: ${REPO}/blob/v${version}/LICENSE\n` +
    `ShortDescription: ${description}\n`;
  return {
    [`${PACKAGE_ID}.yaml`]: `${head('version')}DefaultLocale: en-US\n${tail('version')}`,
    [`${PACKAGE_ID}.installer.yaml`]:
      head('installer') +
      'Platform:\n- Windows.Desktop\nMinimumOSVersion: 10.0.17763.0\n' +
      'InstallerType: nullsoft\nScope: machine\nElevationRequirement: elevatesSelf\n' +
      `Installers:\n- Architecture: x64\n  InstallerUrl: ${REPO}/releases/download/v${version}/${setupName(version)}\n` +
      `  InstallerSha256: ${installerSha256.toUpperCase()}\n` +
      tail('installer'),
    [`${PACKAGE_ID}.locale.en-US.yaml`]:
      head('defaultLocale') +
      locale('en-US', 'Find what fills your disk and free up space safely.') +
      tail('defaultLocale'),
    [`${PACKAGE_ID}.locale.ja-JP.yaml`]:
      head('locale') +
      locale('ja-JP', 'ディスクを使っているものを見つけ、安全に空き容量を増やします。') +
      tail('locale'),
  };
}

export function collectRelease({ rootDir = root, tag = null } = {}) {
  const version = readVersion(
    fs.readFileSync(path.join(rootDir, 'app', 'src-tauri', 'tauri.conf.json'), 'utf8'),
  );
  if (tag !== null) checkTag(tag, version);
  const release = path.join(rootDir, 'target', 'release');
  const files = [
    ['nsis', setupName(version)],
    ['portable', zipName(version)],
  ].map(([dir, name]) => {
    const file = path.join(release, 'bundle', dir, name);
    if (!fs.existsSync(file)) throw new Error(`${file} not found (build it first)`);
    return { name, data: fs.readFileSync(file) };
  });

  // Fresh folders: files of an earlier version must not slip into this release.
  const dist = path.join(release, 'dist');
  const winget = path.join(release, 'winget');
  for (const d of [dist, winget]) {
    fs.rmSync(d, { recursive: true, force: true });
    fs.mkdirSync(d, { recursive: true });
  }
  for (const f of files) fs.writeFileSync(path.join(dist, f.name), f.data);
  fs.writeFileSync(path.join(dist, 'SHA256SUMS.txt'), checksums(files));
  for (const [name, text] of Object.entries(wingetManifests(version, sha256(files[0].data)))) {
    fs.writeFileSync(path.join(winget, name), text);
  }
  return { version, dist, winget };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    const i = process.argv.indexOf('--tag');
    if (i >= 0 && !process.argv[i + 1]) throw new Error('--tag needs a value');
    const r = collectRelease({ tag: i >= 0 ? process.argv[i + 1] : null });
    console.log(fs.readFileSync(path.join(r.dist, 'SHA256SUMS.txt'), 'utf8').trimEnd());
    console.log(`release files: ${r.dist}\nwinget manifests: ${r.winget}`);
  } catch (e) {
    console.error(`release-files: ${e.message}`);
    process.exit(1);
  }
}
