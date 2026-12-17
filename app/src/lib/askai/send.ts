import { planOpen } from './query';

export interface SendDeps {
  copy(text: string): Promise<void>;
  open(url: string): Promise<void>;
}

export interface SendResult {
  /** The question did not fit into the URL: the user has to paste it. */
  pasteOnly: boolean;
  /** Copying to the clipboard failed. */
  copyFailed: boolean;
}

/**
 * "Copy and open": copies `question` to the clipboard and opens the AI service in the browser
 * with the question prefilled. If the question is too long for a URL, the service is opened
 * without it and the clipboard is the only way to hand it over.
 * Throws if the template does not give an https: URL, or if the question could not be handed
 * over at all (too long and not copied).
 */
export async function sendQuestion(
  deps: SendDeps,
  urlTemplate: string,
  question: string,
): Promise<SendResult> {
  const plan = planOpen(urlTemplate, question);
  if (!plan) throw new Error('the URL template does not produce an https URL');
  let copyFailed = false;
  try {
    await deps.copy(question);
  } catch {
    copyFailed = true;
  }
  if (copyFailed && plan.pasteOnly) throw new Error('the question could not be copied');
  await deps.open(plan.url);
  return { pasteOnly: plan.pasteOnly, copyFailed };
}

/** Writes to the clipboard, falling back to `execCommand` where the async API is blocked. */
export async function copyToClipboard(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    return;
  } catch {
    // fall through to the legacy path
  }
  const area = document.createElement('textarea');
  area.value = text;
  area.setAttribute('readonly', '');
  area.style.position = 'fixed';
  area.style.opacity = '0';
  document.body.appendChild(area);
  area.select();
  try {
    if (!document.execCommand('copy')) throw new Error('copy command failed');
  } finally {
    area.remove();
  }
}
