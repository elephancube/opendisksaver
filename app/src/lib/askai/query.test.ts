import { describe, expect, it } from 'vitest';
import { buildQuestion, cutKeepingName, formatSize, shortenMiddle } from './question';
import { buildProviderUrl, countCodePoints, isHttpsUrl, planOpen } from './query';
import { defaultTemplates, validateTemplate, validateTemplates } from './providers';

const item = {
  path: 'C:\\Users\\alice\\AppData\\Local\\Temp',
  isDir: true,
  sizeBytes: 3.5 * 1024 ** 3,
  verdict: 'safeToDelete' as const,
  reason: 'Temporary files of alice@example.com',
};

describe('buildQuestion', () => {
  it('builds an English question', () => {
    const q = buildQuestion(item, { lang: 'en' });
    expect(q).toContain('What is this folder');
    expect(q).toContain('Name: Temp');
    expect(q).toContain('Location: %USERPROFILE%\\AppData\\Local');
    expect(q).toContain('Size: 3.5 GB');
    expect(q).toContain('safe to delete');
    expect(q).toContain('OS: Windows');
    expect(q.toLowerCase()).not.toContain('alice');
  });

  it('builds a Japanese question for a file', () => {
    const q = buildQuestion(
      { path: 'C:\\hiberfil.sys', isDir: false, sizeBytes: 16 * 1024 ** 3 },
      { lang: 'ja' },
    );
    expect(q).toContain('このファイルは何ですか');
    expect(q).toContain('名前: hiberfil.sys');
    expect(q).toContain('場所: C:\\');
    expect(q).toContain('容量: 16.0 GB');
  });

  it('masks the user name even when it is the last component', () => {
    const q = buildQuestion({ path: 'C:\\Users\\山田太郎', isDir: true }, { lang: 'ja' });
    expect(q).not.toContain('山田');
    expect(q).toContain('%USERPROFILE%');
  });

  it('sends only the file name when asked', () => {
    const q = buildQuestion(
      { path: '\\\\nas\\clients\\ACME Corp\\plan.xlsx', isDir: false },
      { lang: 'en', fileNameOnly: true },
    );
    expect(q).toContain('Name: plan.xlsx');
    expect(q).not.toContain('ACME');
    expect(q).not.toContain('nas');
    expect(q).not.toContain('Location');
  });

  it('masks UNC hosts', () => {
    const q = buildQuestion({ path: '\\\\nas01\\share\\a.bin', isDir: false }, { lang: 'en' });
    expect(q).toContain('\\\\<host>\\share');
    expect(q).not.toContain('nas01');
  });

  it('keeps long questions within the limit and keeps the start and the file name', () => {
    const deep = 'C:\\' + Array.from({ length: 200 }, (_, i) => `folder_number_${i}`).join('\\');
    const q = buildQuestion({ path: `${deep}\\target-file.bin`, isDir: false }, { lang: 'en' });
    expect(countCodePoints(q)).toBeLessThanOrEqual(2000);
    expect(q).toContain('Name: target-file.bin');
    expect(q).toContain('…');
    expect(q.startsWith('What is this file')).toBe(true);
  });

  it('hard-cuts very long reasons but keeps the name at the end', () => {
    const q = buildQuestion(
      { path: 'C:\\a\\wanted.dat', isDir: false, reason: 'x'.repeat(5000) },
      { lang: 'en' },
    );
    expect(countCodePoints(q)).toBeLessThanOrEqual(2000);
    expect(q.endsWith('wanted.dat')).toBe(true);
    expect(q.startsWith('What is this file')).toBe(true);
  });

  it('counts code points, not UTF-16 units', () => {
    const q = buildQuestion(
      { path: `C:\\${'😀'.repeat(1500)}\\f.txt`, isDir: false },
      { lang: 'en', maxLength: 300 },
    );
    expect(countCodePoints(q)).toBeLessThanOrEqual(300);
    expect(q).not.toMatch(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])/);
  });
});

describe('helpers', () => {
  it('formats sizes', () => {
    expect(formatSize(0)).toBe('0 B');
    expect(formatSize(1536)).toBe('1.5 KB');
    expect(formatSize(16 * 1024 ** 3)).toBe('16.0 GB');
  });
  it('shortens in the middle', () => {
    expect(shortenMiddle('abcdefghij', 5)).toBe('ab…ij');
    expect(shortenMiddle('abc', 5)).toBe('abc');
    expect(countCodePoints(shortenMiddle('x'.repeat(100), 20))).toBe(20);
  });
  it('cuts keeping the name', () => {
    const out = cutKeepingName('s'.repeat(100) + 'name.txt', 'name.txt', 40);
    expect(countCodePoints(out)).toBeLessThanOrEqual(40);
    expect(out.endsWith('name.txt')).toBe(true);
  });
});

describe('URL building', () => {
  it('encodes the question', () => {
    expect(buildProviderUrl('https://chatgpt.com/?q={query}', 'a b&c=日本')).toBe(
      'https://chatgpt.com/?q=a%20b%26c%3D%E6%97%A5%E6%9C%AC',
    );
  });
  it('does not expand placeholders inside the question', () => {
    expect(buildProviderUrl('https://x.test/?q={query}', '{query}')).toBe(
      'https://x.test/?q=%7Bquery%7D',
    );
  });
  it('survives unpaired surrogates', () => {
    expect(() => buildProviderUrl('https://x.test/?q={query}', 'a\uD800b')).not.toThrow();
  });
  it('plans a normal open', () => {
    const plan = planOpen('https://claude.ai/new?q={query}', 'hello');
    expect(plan).toEqual({ url: 'https://claude.ai/new?q=hello', pasteOnly: false });
  });
  it('falls back to paste-only when the URL is too long', () => {
    const plan = planOpen('https://claude.ai/new?q={query}', '日本語'.repeat(500));
    expect(plan).toEqual({ url: 'https://claude.ai/new?q=', pasteOnly: true });
  });
  it('refuses templates that do not produce https', () => {
    expect(planOpen('javascript:alert({query})', 'x')).toBeNull();
    expect(planOpen('http://x.test/?q={query}', 'x')).toBeNull();
    expect(isHttpsUrl('https://x.test')).toBe(true);
    expect(isHttpsUrl('file:///c:/x')).toBe(false);
  });
});

describe('template validation', () => {
  const ok = { name: 'X', url: 'https://x.test/?q={query}' };
  it('accepts the defaults', () => {
    for (const lang of ['en', 'ja'] as const) {
      const defaults = defaultTemplates(lang);
      expect(defaults).toHaveLength(3);
      expect(validateTemplates(defaults)).toEqual([null, null, null]);
    }
    expect(defaultTemplates('ja')[2].name).toBe('Google AIモード');
  });
  it('accepts a valid template', () => {
    expect(validateTemplate(ok)).toBeNull();
    expect(validateTemplate({ ...ok, url: 'HTTPS://x.test/{query}' })).toBeNull();
  });
  it.each([
    ['http://x.test/?q={query}', 'scheme'],
    ['javascript:alert({query})', 'scheme'],
    ['file:///c:/{query}', 'scheme'],
    ['ftp://x.test/{query}', 'scheme'],
    ['//x.test/?q={query}', 'scheme'],
    ['https://x.test/', 'placeholder'],
    ['https://{query}.evil.test/', 'host'],
    ['https://user@x.test/?q={query}', 'host'],
    ['https:///?q={query}', 'host'],
  ])('rejects %s', (url, error) => {
    expect(validateTemplate({ name: 'X', url })).toBe(error);
  });
  it('rejects empty and over-long fields', () => {
    expect(validateTemplate({ ...ok, name: '  ' })).toBe('name');
    expect(validateTemplate({ ...ok, name: 'n'.repeat(65) })).toBe('name');
    expect(validateTemplate({ ...ok, url: `https://x.test/${'a'.repeat(2100)}{query}` })).toBe(
      'tooLong',
    );
  });
});
