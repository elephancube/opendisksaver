import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { zipName } from './build-portable.mjs';
import {
  checkTag,
  checksums,
  collectRelease,
  setupName,
  sha256,
  wingetManifests,
} from './release-files.mjs';

describe('release helpers', () => {
  it('writes checksums sha256sum can read', () => {
    expect(checksums([{ name: 'a.exe', data: Buffer.from('abc') }])).toBe(
      'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  a.exe\n',
    );
  });

  it('accepts only the tag of the version', () => {
    expect(() => checkTag('v1.2.3', '1.2.3')).not.toThrow();
    for (const t of ['1.2.3', 'v1.2.4', 'v1.2.3-rc.1', '']) {
      expect(() => checkTag(t, '1.2.3')).toThrow(/does not match/);
    }
  });

  it('points the winget manifests at the released installer', () => {
    const m = wingetManifests('1.2.3', 'ab12');
    const installer = m['Elephancube.OpenDiskSaver.installer.yaml'];
    expect(installer).toContain(
      'InstallerUrl: https://github.com/elephancube/opendisksaver/releases/download/v1.2.3/OpenDiskSaver_1.2.3_x64-setup.exe',
    );
    expect(installer).toContain('InstallerSha256: AB12');
    expect(Object.keys(m)).toHaveLength(4);
    for (const text of Object.values(m)) expect(text).toContain('PackageVersion: 1.2.3\n');
  });
});

describe('collectRelease', () => {
  let dir;
  beforeEach(() => {
    dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ods-release-'));
    const write = (rel, text) => {
      const f = path.join(dir, rel);
      fs.mkdirSync(path.dirname(f), { recursive: true });
      fs.writeFileSync(f, text);
    };
    write('app/src-tauri/tauri.conf.json', JSON.stringify({ version: '1.2.3' }));
    write(`target/release/bundle/nsis/${setupName('1.2.3')}`, 'setup');
    write(`target/release/bundle/portable/${zipName('1.2.3')}`, 'zip');
    write('target/release/dist/OpenDiskSaver_1.0.0_x64-setup.exe', 'old');
  });
  afterEach(() => fs.rmSync(dir, { recursive: true, force: true }));

  it('collects only the files of this version', () => {
    const r = collectRelease({ rootDir: dir, tag: 'v1.2.3' });
    expect(fs.readdirSync(r.dist).sort()).toEqual(
      [setupName('1.2.3'), zipName('1.2.3'), 'SHA256SUMS.txt'].sort(),
    );
    expect(fs.readFileSync(path.join(r.dist, 'SHA256SUMS.txt'), 'utf8')).toContain(
      `${sha256('setup')}  ${setupName('1.2.3')}`,
    );
  });

  it('fails when a build is missing', () => {
    fs.rmSync(path.join(dir, 'target/release/bundle/portable'), { recursive: true });
    expect(() => collectRelease({ rootDir: dir })).toThrow(/not found/);
  });
});
