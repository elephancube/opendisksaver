import { describe, expect, it, vi } from 'vitest';
import { sendQuestion } from './send';

function deps(copyError = false) {
  return {
    copy: vi.fn(() => (copyError ? Promise.reject(new Error('no')) : Promise.resolve())),
    open: vi.fn(() => Promise.resolve()),
  };
}

describe('sendQuestion', () => {
  it('copies and opens the prefilled URL', async () => {
    const d = deps();
    const r = await sendQuestion(d, 'https://claude.ai/new?q={query}', 'What is this?');
    expect(d.copy).toHaveBeenCalledWith('What is this?');
    expect(d.open).toHaveBeenCalledWith('https://claude.ai/new?q=What%20is%20this%3F');
    expect(r).toEqual({ pasteOnly: false, copyFailed: false });
  });

  it('still opens when only the clipboard failed', async () => {
    const d = deps(true);
    const r = await sendQuestion(d, 'https://x.test/?q={query}', 'hi');
    expect(d.open).toHaveBeenCalledOnce();
    expect(r.copyFailed).toBe(true);
  });

  it('opens without the question when it is too long, relying on the clipboard', async () => {
    const d = deps();
    const r = await sendQuestion(d, 'https://x.test/?q={query}', '日本語'.repeat(600));
    expect(d.open).toHaveBeenCalledWith('https://x.test/?q=');
    expect(r.pasteOnly).toBe(true);
  });

  it('opens nothing when the question is too long and could not be copied', async () => {
    const d = deps(true);
    await expect(sendQuestion(d, 'https://x.test/?q={query}', 'あ'.repeat(1000))).rejects.toThrow();
    expect(d.open).not.toHaveBeenCalled();
  });

  it('never opens a non-https URL', async () => {
    const d = deps();
    await expect(sendQuestion(d, 'http://x.test/?q={query}', 'x')).rejects.toThrow();
    await expect(sendQuestion(d, 'javascript:void({query})', 'x')).rejects.toThrow();
    expect(d.open).not.toHaveBeenCalled();
    expect(d.copy).not.toHaveBeenCalled();
  });
});
