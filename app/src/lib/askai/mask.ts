/*
 * Masking of personal information before text leaves the app (spec 11, "Ask AI").
 *
 * Masked: the Windows user name (profile paths such as C:\Users\<name>, and any other
 * standalone occurrence of a name found that way), UNC host names (\\host\share becomes
 * \\<host>\share) and e-mail addresses. Extended-length prefixes (\\?\, \\.\, \\?\UNC\) are
 * normalized first. The functions are pure and idempotent.
 */

// Private-use characters stand in for the final placeholders while the text is processed, so
// that a user name such as "user" can never match inside a placeholder.
const S_PROFILE = '\uE000';
const S_USER = '\uE001';
const S_HOST = '\uE002';
const S_EMAIL = '\uE003';
const SENTINELS = /[\uE000-\uE003]/g;

const FINAL: Record<string, string> = {
  [S_PROFILE]: '%USERPROFILE%',
  [S_USER]: '<user>',
  [S_HOST]: '<host>',
  [S_EMAIL]: '<email>',
};

/** Profile folders that are not a person's name. */
const SHARED_PROFILES = new Set(['public', 'default', 'default user', 'all users']);

const WORD = String.raw`\p{L}\p{N}_`;
const NAME = String.raw`[^\\/:*?"<>|\r\n\uE000-\uE003]+`;
const PROFILE_DIR = String.raw`(?:Users|Documents and Settings)`;

// \\?\UNC\host\share, \\.\UNC\host\share (either slash) -> \\host\share
const EXT_UNC = /[\\/]{2}[?.][\\/]UNC[\\/]/giu;
// \\?\C:\..., \\.\C:\... -> C:\...
const EXT_DRIVE = /[\\/]{2}[?.][\\/](?=[A-Za-z]:)/gu;

const DRIVE_PROFILE = new RegExp(
  String.raw`(?<![${WORD}\\/])(?:[A-Za-z]:|Volume\{[^}\s]*\})[\\/]+${PROFILE_DIR}[\\/]+(${NAME})`,
  'giu',
);
const OTHER_PROFILE = new RegExp(String.raw`([\\/]${PROFILE_DIR}[\\/]+)(${NAME})`, 'giu');

const UNC_HOST =
  /(?<![\\/\p{L}\p{N}_:.])[\\/]{2}(?![?.][\\/])[^\\/\s"'<>|*?:\uE000-\uE003]+(?=[\\/]|\s|["']|$)/gu;

const EMAIL = /[\p{L}\p{N}._%+'’-]+@[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)*\.\p{L}{2,}/gu;

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/** Trims the name of a profile folder; shared profiles (Public, Default, ...) are kept as they are. */
function isPersonal(name: string): boolean {
  const trimmed = name.trim();
  return trimmed !== '' && !SHARED_PROFILES.has(trimmed.toLowerCase());
}

/**
 * Replaces personal information in `text`. Safe to call on a whole question or on a single path.
 * `knownUserNames` are masked wherever they appear as a standalone word, in addition to the
 * names found in profile paths.
 */
export function maskText(text: string, knownUserNames: readonly string[] = []): string {
  let out = text.replace(SENTINELS, '');
  const names = new Map<string, string>();
  const remember = (name: string) => {
    const trimmed = name.trim();
    if (trimmed !== '') names.set(trimmed.toLowerCase(), trimmed);
  };
  knownUserNames.filter(isPersonal).forEach(remember);

  out = out.replace(EXT_UNC, '\\\\').replace(EXT_DRIVE, '');

  out = out.replace(UNC_HOST, () => `\\\\${S_HOST}`);

  out = out.replace(DRIVE_PROFILE, (match: string, name: string) => {
    if (!isPersonal(name)) return match;
    remember(name);
    return S_PROFILE;
  });
  out = out.replace(OTHER_PROFILE, (match: string, dir: string, name: string) => {
    if (!isPersonal(name)) return match;
    remember(name);
    return dir + S_USER;
  });

  out = out.replace(EMAIL, S_EMAIL);

  // Longest first, so that "John Smith" goes before "John".
  const ordered = [...names.values()].sort((a, b) => b.length - a.length);
  for (const name of ordered) {
    // Scripts written without spaces (Japanese) cannot be matched by word boundaries.
    const bounded = !/\P{ASCII}/u.test(name);
    const pattern = bounded
      ? String.raw`(?<![${WORD}])${escapeRegExp(name)}(?![${WORD}])`
      : escapeRegExp(name);
    const re = new RegExp(pattern, 'giu');
    out = out.replace(re, S_USER);
  }

  return out.replace(/[\uE000-\uE003]/g, (c) => FINAL[c]);
}

/** Last component of a Windows path (a drive root such as `C:\` is returned as is). */
export function lastComponent(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '');
  if (/^[A-Za-z]:$/.test(trimmed) || trimmed === '') return path;
  const at = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'));
  return at < 0 ? trimmed : trimmed.slice(at + 1);
}

/** The folder containing the last component, without a trailing separator (`C:\` stays). */
export function parentPath(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '');
  const at = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'));
  if (at < 0) return '';
  const parent = trimmed.slice(0, at);
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent;
}
