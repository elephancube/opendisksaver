import { describe, expect, it } from 'vitest';
import { lastComponent, maskText, parentPath } from './mask';

describe('maskText: profile paths', () => {
  it.each([
    ['C:\\Users\\alice\\Documents\\a.txt', '%USERPROFILE%\\Documents\\a.txt', 'alice'],
    ['c:\\users\\ALICE\\Desktop', '%USERPROFILE%\\Desktop', 'ALICE'],
    ['C:/Users/alice/Downloads/x.zip', '%USERPROFILE%/Downloads/x.zip', 'alice'],
    [
      'C:\\Users\\山田太郎\\AppData\\Local\\Temp',
      '%USERPROFILE%\\AppData\\Local\\Temp',
      '山田太郎',
    ],
    ['D:\\Users\\Müller\\x', '%USERPROFILE%\\x', 'Müller'],
    ['C:\\Users\\John Smith\\Documents', '%USERPROFILE%\\Documents', 'John Smith'],
    ['C:\\Users\\ALICE~1\\x', '%USERPROFILE%\\x', 'ALICE~1'],
    ['\\\\?\\C:\\Users\\alice\\x', '%USERPROFILE%\\x', 'alice'],
    ['\\\\.\\C:\\Users\\alice\\x', '%USERPROFILE%\\x', 'alice'],
    ['C:\\Documents and Settings\\alice\\x', '%USERPROFILE%\\x', 'alice'],
    ['C:\\Users\\alice', '%USERPROFILE%', 'alice'],
  ])('%s', (input, expected, name) => {
    const out = maskText(input);
    expect(out).toBe(expected);
    expect(out.toLowerCase()).not.toContain(name.toLowerCase());
  });

  it('masks profiles that are not on a drive root', () => {
    const out = maskText('\\\\?\\Volume{1234-abcd}\\Users\\alice\\x');
    expect(out).not.toMatch(/alice/i);
    const backup = maskText('D:\\Backup\\Users\\alice\\Pictures');
    expect(backup).toBe('D:\\Backup\\Users\\<user>\\Pictures');
  });

  it('keeps shared profiles', () => {
    expect(maskText('C:\\Users\\Public\\Documents')).toBe('C:\\Users\\Public\\Documents');
    expect(maskText('C:\\Users\\Default\\NTUSER.DAT')).toBe('C:\\Users\\Default\\NTUSER.DAT');
    expect(maskText('C:\\Users\\All Users\\x')).toBe('C:\\Users\\All Users\\x');
  });

  it('masks the user name wherever it appears as a word', () => {
    const out = maskText(
      'C:\\Users\\alice\\Documents\\alice backup\\alice.txt and D:\\Work\\Alice-notes',
    );
    expect(out).not.toMatch(/alice/i);
    expect(out).toContain('%USERPROFILE%\\Documents');
  });

  it('masks Japanese names inside file names too', () => {
    const out = maskText('C:\\Users\\山田\\Documents\\山田の履歴書.docx');
    expect(out).not.toContain('山田');
  });

  it('does not touch words that merely contain the name', () => {
    expect(maskText('C:\\Users\\al\\x\\alpha.txt')).toBe('%USERPROFILE%\\x\\alpha.txt');
  });

  it('masks names given by the caller', () => {
    const out = maskText('D:\\data\\carol\\x', ['carol']);
    expect(out).toBe('D:\\data\\<user>\\x');
  });

  it('does not let the placeholder text match a user name', () => {
    const out = maskText('C:\\Users\\user\\x C:\\Users\\profile\\y');
    expect(out).toBe('%USERPROFILE%\\x %USERPROFILE%\\y');
  });
});

describe('maskText: UNC', () => {
  it.each([
    ['\\\\fileserver\\share\\dir\\a.txt', '\\\\<host>\\share\\dir\\a.txt'],
    ['\\\\FILESERVER.corp.example.com\\Share', '\\\\<host>\\Share'],
    ['\\\\10.0.0.5\\c$\\x', '\\\\<host>\\c$\\x'],
    ['\\\\?\\UNC\\fileserver\\share\\a', '\\\\<host>\\share\\a'],
    ['\\\\.\\UNC\\fileserver\\share\\a', '\\\\<host>\\share\\a'],
    ['//fileserver/share/a', '\\\\<host>/share/a'],
    ['\\\\サーバー\\共有\\a', '\\\\<host>\\共有\\a'],
  ])('%s', (input, expected) => {
    expect(maskText(input)).toBe(expected);
  });

  it('masks hosts in running text and on several lines', () => {
    const out = maskText('Location: \\\\nas01\\media\nother: \\\\nas02\\x');
    expect(out).toBe('Location: \\\\<host>\\media\nother: \\\\<host>\\x');
  });

  it('masks the profile on a home share', () => {
    const out = maskText('\\\\nas01\\Users\\alice\\x');
    expect(out).toBe('\\\\<host>\\Users\\<user>\\x');
  });

  it('leaves URLs and local paths alone', () => {
    expect(maskText('https://example.com/a//b')).toBe('https://example.com/a//b');
    expect(maskText('C:\\dir\\\\sub')).toBe('C:\\dir\\\\sub');
  });
});

describe('maskText: e-mail addresses', () => {
  it('masks several addresses', () => {
    expect(maskText('a.b+tag@example.com, c_d@mail.example.co.jp')).toBe('<email>, <email>');
  });

  it('masks addresses in paths', () => {
    expect(maskText('D:\\Mail\\bob@example.com\\inbox.pst')).toBe('D:\\Mail\\<email>\\inbox.pst');
    expect(maskText('D:\\Mail\\save-bob@example.com.pdf')).not.toContain('bob');
  });

  it('masks an address used as profile name', () => {
    const out = maskText('C:\\Users\\bob@example.com\\x');
    expect(out).toBe('%USERPROFILE%\\x');
  });

  it('masks international addresses', () => {
    expect(maskText('太郎@例え.jp')).toBe('<email>');
  });

  it('keeps text without addresses', () => {
    expect(maskText('size @ 3 MB, user@host')).toBe('size @ 3 MB, user@host');
  });
});

describe('maskText: general', () => {
  it('is idempotent', () => {
    const input =
      'C:\\Users\\alice\\a bob@example.com \\\\srv\\share and \\\\?\\UNC\\srv2\\s D:\\Users\\山田\\x';
    const once = maskText(input);
    expect(maskText(once)).toBe(once);
  });

  it('never leaks the user name in a mixed text', () => {
    const input = [
      'C:\\Users\\Tsuneaki\\OneDrive\\x.txt',
      '\\\\?\\C:\\USERS\\tsuneaki\\AppData',
      'c:/users/TSUNEAKI/y',
      'mail tsuneaki@example.com',
      '\\\\HOST-tsuneaki\\share',
    ].join('\n');
    expect(maskText(input).toLowerCase()).not.toContain('tsuneaki');
  });

  it('removes private-use characters from the input', () => {
    expect(maskText('a\uE000b\uE003c')).toBe('abc');
  });

  it('leaves ordinary text unchanged', () => {
    expect(maskText('C:\\Windows\\System32\\hiberfil.sys')).toBe(
      'C:\\Windows\\System32\\hiberfil.sys',
    );
    expect(maskText('')).toBe('');
  });
});

describe('path helpers', () => {
  it('splits paths', () => {
    expect(lastComponent('C:\\a\\b\\c.txt')).toBe('c.txt');
    expect(lastComponent('C:/a/b/')).toBe('b');
    expect(lastComponent('C:\\')).toBe('C:\\');
    expect(parentPath('C:\\a\\b\\c.txt')).toBe('C:\\a\\b');
    expect(parentPath('C:\\a')).toBe('C:\\');
    expect(parentPath('name')).toBe('');
  });
});
