// Builds OpenDiskSaver_<version>_x64-portable.zip from an existing release build:
// opendisksaver.exe, ods-mft-helper.exe, LICENSE, THIRD_PARTY_NOTICES.md, README-portable.txt.
//
// Run `pnpm tauri build` first (it builds both executables into target\release). Usage:
//   pnpm build:portable            # writes target\release\bundle\portable\<name>.zip
// No dependencies: the zip is written by hand (deflate via node:zlib).
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import fs from 'node:fs';
import zlib from 'node:zlib';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

export const README_PORTABLE = `OpenDiskSaver (portable) / ポータブル版
=========================================

English
-------
Unzip this folder anywhere and run opendisksaver.exe. Nothing is installed.

* Fast scan (administrator): ods-mft-helper.exe is started with administrator rights after a
  UAC prompt. If this folder is writable by your account, any program running as you could
  replace the helper first. OpenDiskSaver therefore REFUSES to run the helper elevated from such
  a folder and uses the standard scan instead. To use the fast scan, unpack into a folder that
  standard users cannot modify (for example under C:\\Program Files, with administrator rights),
  or use the installer, which does this for you.
* Settings are stored in %APPDATA%\\OpenDiskSaver (settings.json); the action journal and logs
  in %LOCALAPPDATA%\\OpenDiskSaver. Deleting this folder does not remove them.
* Microsoft Edge WebView2 Runtime is required (included with Windows 11 and current Windows 10).
  The portable version does not install it.
* The app itself makes no network calls.

日本語
------
フォルダーに展開して opendisksaver.exe を実行してください。インストールは不要です。

* 高速スキャン（管理者権限）: UAC の確認後に ods-mft-helper.exe を管理者権限で起動します。
  このフォルダーがあなたのアカウントで書き込み可能な場合、あなたの権限で動く任意のプログラムが
  先にヘルパーを差し替えられるおそれがあります。そのため OpenDiskSaver は、そのようなフォルダー
  からはヘルパーを管理者権限で起動せず、通常のスキャンに切り替えます。高速スキャンを使うには、
  一般ユーザーが変更できないフォルダー（例: 管理者権限で C:\\Program Files の下）に展開するか、
  インストーラー版をご利用ください。
* 設定は %APPDATA%\\OpenDiskSaver（settings.json）、操作履歴（ジャーナル）とログは
  %LOCALAPPDATA%\\OpenDiskSaver に保存されます。このフォルダーを削除しても消えません。
* Microsoft Edge WebView2 ランタイムが必要です（Windows 11 と最新の Windows 10 に含まれます）。
  ポータブル版はこれをインストールしません。
* アプリ自体はネットワーク通信を行いません。
`;

/** `version` from tauri.conf.json text. */
export function readVersion(confText) {
  const v = JSON.parse(confText).version;
  if (typeof v !== 'string' || !/^\d+\.\d+\.\d+([-+][0-9A-Za-z.-]+)?$/.test(v)) {
    throw new Error(`invalid version in tauri.conf.json: ${JSON.stringify(v)}`);
  }
  return v;
}

export function zipName(version) {
  return `OpenDiskSaver_${version}_x64-portable.zip`;
}

const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

export function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = CRC_TABLE[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

/**
 * Builds a zip archive. `entries`: [{ name, data: Buffer }]. UTF-8 names, fixed timestamp
 * (so the output depends only on the inputs).
 */
export function makeZip(entries) {
  const DOS_TIME = 0;
  const DOS_DATE = (46 << 9) | (1 << 5) | 1; // 2026-01-01
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const { name, data } of entries) {
    const nameBuf = Buffer.from(name, 'utf8');
    const deflated = zlib.deflateRawSync(data, { level: 9 });
    const useDeflate = deflated.length < data.length;
    const body = useDeflate ? deflated : data;
    const method = useDeflate ? 8 : 0;
    const crc = crc32(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6); // UTF-8 names
    local.writeUInt16LE(method, 8);
    local.writeUInt16LE(DOS_TIME, 10);
    local.writeUInt16LE(DOS_DATE, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(body.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    locals.push(local, nameBuf, body);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0x0800, 8);
    central.writeUInt16LE(method, 10);
    central.writeUInt16LE(DOS_TIME, 12);
    central.writeUInt16LE(DOS_DATE, 14);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(body.length, 20);
    central.writeUInt32LE(data.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt32LE(offset, 42);
    centrals.push(central, nameBuf);
    offset += 30 + nameBuf.length + body.length;
  }
  const centralBuf = Buffer.concat(centrals);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(centralBuf.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, centralBuf, end]);
}

/** Entry names and sizes of a zip made by [makeZip] (also used by the CI check). */
export function listZip(zip) {
  const eocd = zip.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  if (eocd < 0) throw new Error('not a zip archive');
  const count = zip.readUInt16LE(eocd + 10);
  let p = zip.readUInt32LE(eocd + 16);
  const out = [];
  for (let i = 0; i < count; i++) {
    if (zip.readUInt32LE(p) !== 0x02014b50) throw new Error('corrupt central directory');
    const size = zip.readUInt32LE(p + 24);
    const nameLen = zip.readUInt16LE(p + 28);
    const extraLen = zip.readUInt16LE(p + 30);
    const commentLen = zip.readUInt16LE(p + 32);
    out.push({ name: zip.toString('utf8', p + 46, p + 46 + nameLen), size });
    p += 46 + nameLen + extraLen + commentLen;
  }
  return out;
}

export const REQUIRED_ENTRIES = [
  'opendisksaver.exe',
  'ods-mft-helper.exe',
  'LICENSE',
  'THIRD_PARTY_NOTICES.md',
  'README-portable.txt',
];

/** Throws unless every required file is in the archive and non-empty. */
export function checkZip(zip) {
  const names = new Map(listZip(zip).map((e) => [e.name, e.size]));
  for (const n of REQUIRED_ENTRIES) {
    if (!names.get(n)) throw new Error(`portable zip is missing or has an empty ${n}`);
  }
  return [...names.keys()];
}

export function buildPortable({ rootDir = root } = {}) {
  const version = readVersion(
    fs.readFileSync(path.join(rootDir, 'app', 'src-tauri', 'tauri.conf.json'), 'utf8'),
  );
  const release = path.join(rootDir, 'target', 'release');
  const sources = [
    ['opendisksaver.exe', path.join(release, 'opendisksaver.exe')],
    ['ods-mft-helper.exe', path.join(release, 'ods-mft-helper.exe')],
    ['LICENSE', path.join(rootDir, 'LICENSE')],
    ['THIRD_PARTY_NOTICES.md', path.join(rootDir, 'THIRD_PARTY_NOTICES.md')],
  ];
  const entries = sources.map(([name, file]) => {
    if (!fs.existsSync(file)) throw new Error(`${file} not found (run \`pnpm tauri build\` first)`);
    return { name, data: fs.readFileSync(file) };
  });
  entries.push({
    name: 'README-portable.txt',
    data: Buffer.from('\ufeff' + README_PORTABLE.replace(/\n/g, '\r\n'), 'utf8'),
  });
  const zip = makeZip(entries);
  checkZip(zip);
  const outDir = path.join(release, 'bundle', 'portable');
  fs.mkdirSync(outDir, { recursive: true });
  const out = path.join(outDir, zipName(version));
  fs.writeFileSync(out, zip);
  return out;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    const out = buildPortable();
    const zip = fs.readFileSync(out);
    console.log(`${out} (${zip.length} bytes)`);
    for (const e of listZip(zip)) console.log(`  ${e.name}  ${e.size}`);
  } catch (e) {
    console.error(e.message);
    process.exit(1);
  }
}
