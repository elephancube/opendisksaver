import { describe, expect, it } from 'vitest';
import zlib from 'node:zlib';
import {
  README_PORTABLE,
  checkZip,
  crc32,
  listZip,
  makeZip,
  readVersion,
  zipName,
} from './build-portable.mjs';

describe('readVersion / zipName', () => {
  it('reads the version and names the archive', () => {
    expect(readVersion('{"version":"1.2.3"}')).toBe('1.2.3');
    expect(zipName('1.2.3')).toBe('OpenDiskSaver_1.2.3_x64-portable.zip');
  });
  it('rejects a missing or odd version', () => {
    expect(() => readVersion('{}')).toThrow();
    expect(() => readVersion('{"version":"../x"}')).toThrow();
  });
});

describe('crc32', () => {
  it('matches the standard check value', () => {
    expect(crc32(Buffer.from('123456789'))).toBe(0xcbf43926);
    expect(crc32(Buffer.alloc(0))).toBe(0);
  });
});

describe('makeZip', () => {
  const text = Buffer.from('hello hello hello hello hello hello');
  const zip = makeZip([
    { name: 'a.txt', data: text },
    { name: 'b.bin', data: Buffer.from([1, 2, 3]) },
  ]);
  it('lists entries and sizes', () => {
    expect(listZip(zip)).toEqual([
      { name: 'a.txt', size: text.length },
      { name: 'b.bin', size: 3 },
    ]);
  });
  it('stores data that inflates back with a matching CRC', () => {
    const method = zip.readUInt16LE(8);
    const csize = zip.readUInt32LE(18);
    const nameLen = zip.readUInt16LE(26);
    const body = zip.subarray(30 + nameLen, 30 + nameLen + csize);
    expect(method).toBe(8);
    const data = zlib.inflateRawSync(body);
    expect(data.equals(text)).toBe(true);
    expect(zip.readUInt32LE(14)).toBe(crc32(text));
  });
  it('is deterministic', () => {
    expect(makeZip([{ name: 'a', data: text }]).equals(makeZip([{ name: 'a', data: text }]))).toBe(
      true,
    );
  });
});

describe('checkZip', () => {
  const full = [
    'opendisksaver.exe',
    'ods-mft-helper.exe',
    'LICENSE',
    'THIRD_PARTY_NOTICES.md',
    'README-portable.txt',
  ].map((name) => ({ name, data: Buffer.from('x') }));
  it('accepts a complete archive', () => {
    expect(checkZip(makeZip(full))).toHaveLength(5);
  });
  it('rejects a missing or empty file', () => {
    expect(() => checkZip(makeZip(full.slice(1)))).toThrow(/opendisksaver\.exe/);
    expect(() =>
      checkZip(
        makeZip([
          { name: 'ods-mft-helper.exe', data: Buffer.alloc(0) },
          ...full.filter((e) => e.name !== 'ods-mft-helper.exe'),
        ]),
      ),
    ).toThrow(/ods-mft-helper/);
  });
});

describe('README_PORTABLE', () => {
  it('covers the risk, data locations and WebView2 in both languages', () => {
    for (const s of ['ods-mft-helper.exe', '%APPDATA%', '%LOCALAPPDATA%', 'WebView2', '差し替え']) {
      expect(README_PORTABLE).toContain(s);
    }
  });
});
