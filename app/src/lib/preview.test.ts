import { describe, expect, it } from 'vitest';
import en from './i18n/locales/en.json';
import ja from './i18n/locales/ja.json';
import type { ExecutionSummary, PreviewSummary, RuleGroup, VolumeBin } from './api';
import {
  binFill,
  canExecute,
  codeMessage,
  excludedMessages,
  executionBlocked,
  freeSpaceDelta,
  groupsOf,
  listedWarnings,
  resultRows,
  typedConfirmation,
  volumeLabel,
  volumeLead,
  volumeName,
  warningMessage,
} from './preview';

const fmt = { number: (n: number) => `n${n}`, bytes: (n: number) => `b${n}` };

function summary(over: Partial<PreviewSummary> = {}): PreviewSummary {
  return {
    dryRun: false,
    items: 3,
    files: 10,
    dirs: 1,
    logical: 100,
    allocated: 120,
    recyclableItems: 3,
    recyclableLogical: 100,
    freedWhenEmptied: 120,
    notRecyclableItems: 0,
    notRecyclableLogical: 0,
    freedIfDeletedPermanently: 0,
    notRecyclableByReason: [],
    merged: 0,
    excluded: 0,
    excludedByReason: [],
    volumes: [],
    warnings: [],
    bulk: null,
    permanentDeleteOffered: false,
    hardlinkedItems: 0,
    manualReviewItems: 0,
    syncDiscoveryIncomplete: false,
    ...over,
  };
}

const bulk = {
  expected: '1500',
  files: 1500,
  logical: 1,
  countThreshold: 1000,
  bytesThreshold: 1,
  countExceeded: true,
  bytesExceeded: false,
};

describe('canExecute / typedConfirmation', () => {
  it('needs items', () => {
    expect(canExecute(summary({ items: 0 }), '')).toBe(false);
  });
  it('needs no typing without a bulk requirement', () => {
    expect(canExecute(summary(), '')).toBe(true);
    expect(typedConfirmation(summary(), 'x')).toBeNull();
  });
  it('requires the exact file count when bulk applies', () => {
    const s = summary({ bulk });
    expect(canExecute(s, '')).toBe(false);
    expect(canExecute(s, '1499')).toBe(false);
    expect(canExecute(s, '1,500')).toBe(false);
    expect(canExecute(s, ' 1500 ')).toBe(true);
    expect(typedConfirmation(s, ' 1500 ')).toBe('1500');
  });
});

describe('warnings', () => {
  it('formats count/size parameters', () => {
    expect(warningMessage({ kind: 'notRecyclable', items: 2, logical: 5 }, fmt)).toEqual({
      key: 'actions.warning.notRecyclable',
      params: { count: 'n2', size: 'b5' },
    });
    expect(warningMessage({ kind: 'folderOnlyScan' }, fmt)).toEqual({
      key: 'actions.warning.folderOnlyScan',
    });
  });
  it('hides warnings that are shown elsewhere', () => {
    const s = summary({
      warnings: [
        { kind: 'dryRun' },
        { kind: 'permanentDeleteIrreversible' },
        { kind: 'recycleFreesAfterEmptying' },
      ],
    });
    expect(listedWarnings(s)).toEqual([{ kind: 'recycleFreesAfterEmptying' }]);
  });
  it('every warning kind has a message in both languages', () => {
    const kinds = [
      'dryRun',
      'recycleFreesAfterEmptying',
      'notRecyclable',
      'overflow',
      'permanentDeleteIrreversible',
      'hardlinks',
      'linkCountsUnknown',
      'folderOnlyScan',
      'syncItemsExcluded',
      'manualPicks',
      'nothingToAct',
    ];
    for (const k of kinds) {
      expect(`actions.warning.${k}` in en).toBe(true);
      expect(`actions.warning.${k}` in ja).toBe(true);
    }
  });
});

describe('codeMessage', () => {
  it('falls back for unknown codes', () => {
    expect(codeMessage('actions.skip', 'missing').key).toBe('actions.skip.missing');
    expect(codeMessage('actions.skip', 'weird')).toEqual({
      key: 'actions.unknownCode',
      params: { code: 'weird' },
    });
  });
  it('translates every backend enum code used in the UI', () => {
    const exclude = [
      'invalidNode',
      'scanRoot',
      'alreadyRemoved',
      'keep',
      'denied',
      'syncFolder',
      'cloudPlaceholder',
      'notIndividuallyScanned',
      'link',
      'onlineOnlyCandidate',
      'needsManualSelection',
      'unrepresentablePath',
      'folderNotActionable',
    ];
    const deny = [
      'volumeRoot',
      'networkLocation',
      'unknownVolume',
      'systemLocationsUnknown',
      'recycleBin',
      'systemVolumeInformation',
      'pagingFile',
      'ntfsMetafile',
      'systemFolder',
      'bootVolumeRootEntry',
      'bootFolder',
      'unresolvedShortName',
      'otherUserProfile',
      'profileFolder',
      'systemRoot',
      'programFiles',
      'programData',
      'containsProtected',
      'noKnownName',
    ];
    const notRecyclable = [
      'network',
      'removable',
      'unsupportedDrive',
      'nukeOnDelete',
      'pathTooLong',
      'capacityUnknown',
      'tooLarge',
      'usageUnknown',
      'overflow',
    ];
    const stop = ['cancelled', 'volumeGone', 'refused', 'executorFailed', 'journalFailed'];
    const check = (prefix: string, codes: string[]) => {
      for (const c of codes) expect(codeMessage(prefix, c).key).toBe(`${prefix}.${c}`);
    };
    check('actions.exclude', exclude);
    check('actions.deny', deny);
    check('actions.notRecyclableReason', notRecyclable);
    check('actions.stop', stop);
  });
});

describe('excludedMessages', () => {
  it('adds the deny reason', () => {
    const m = excludedMessages({
      node: 1,
      path: 'C:\\Windows',
      reason: 'denied',
      deny: 'systemRoot',
      blocker: null,
    });
    expect(m.map((x) => x.key)).toEqual(['actions.exclude.denied', 'actions.deny.systemRoot']);
  });
  it('explains a blocked folder', () => {
    const m = excludedMessages({
      node: 1,
      path: 'C:\\x',
      reason: 'folderNotActionable',
      deny: null,
      blocker: { node: 2, path: 'C:\\x\\y', reason: 'syncFolder', deny: null, count: 3 },
    });
    expect(m.map((x) => x.key)).toEqual([
      'actions.exclude.folderNotActionable',
      'actions.blockedBy',
      'actions.exclude.syncFolder',
    ]);
    expect(m[1].params).toEqual({ path: 'C:\\x\\y', count: 3 });
  });
});

describe('incomplete sync-folder discovery', () => {
  it('blocks real execution but allows a dry run', () => {
    const s = summary({ syncDiscoveryIncomplete: true });
    expect(executionBlocked(s)).toBe(true);
    expect(canExecute(s, '')).toBe(false);
    const dry = summary({ syncDiscoveryIncomplete: true, dryRun: true });
    expect(executionBlocked(dry)).toBe(false);
    expect(canExecute(dry, '')).toBe(true);
  });
  it('names the sources that could not be read', () => {
    const m = warningMessage(
      { kind: 'syncDiscoveryIncomplete', sources: ['cloudFiles', 'dropboxInfo'] },
      fmt,
    );
    expect(m.key).toBe('actions.warning.syncDiscoveryIncomplete');
    expect(m.params).toEqual({ sources: 'Cloud Files, Dropbox' });
    expect(m.key in en && m.key in ja).toBe(true);
  });
});

describe('bins and volumes', () => {
  const bin = (over: Partial<VolumeBin>): VolumeBin => ({
    volume: 'c:',
    drive: 'fixed',
    volumeSize: null,
    nukeOnDelete: false,
    capacity: 100,
    capacitySource: 'volume',
    used: 25,
    binDirLen: null,
    mountPath: null,
    ...over,
  });
  it('computes the fill ratio', () => {
    expect(binFill(bin({}))).toBe(0.25);
    expect(binFill(bin({ used: 500 }))).toBe(1);
    expect(binFill(bin({ capacity: null }))).toBeNull();
    expect(binFill(bin({ used: null }))).toBeNull();
    expect(binFill(bin({ capacity: 0 }))).toBeNull();
  });
  it('names volumes by drive letter when possible', () => {
    expect(volumeLabel('c:')).toBe('C:');
    expect(volumeLabel('\\\\?\\d:\\')).toBe('D:');
    expect(volumeLabel('\\\\?\\volume{abc}')).toBe('\\\\?\\volume{abc}');
  });
  it('names volumes by their mount path when known', () => {
    expect(volumeName('{abc}', 'C:\\')).toBe('C:');
    expect(volumeName('{abc}', 'd:\\')).toBe('D:');
    expect(volumeName('{abc}', 'C:\\Mount\\Data\\')).toBe('C:\\Mount\\Data');
    expect(volumeName('{abc}', null)).toBe('{abc}');
    expect(volumeName('c:', undefined)).toBe('C:');
    expect(volumeLead('{abc}', 'X:\\')).toBe('X');
    expect(volumeLead('c:', null)).toBe('C');
    expect(volumeLead('{abc}', 'C:\\Mount\\Data\\')).toBe('C:\\Mount\\Data');
  });
  it('computes free space change', () => {
    expect(freeSpaceDelta({ before: 10, after: 25 })).toBe(15);
    expect(freeSpaceDelta({ before: null, after: 25 })).toBeNull();
  });
});

describe('resultRows', () => {
  const t = (items: number) => ({ items, logical: items * 10, freed: 0 });
  const base: ExecutionSummary = {
    action: 'recycle',
    operation: null,
    dryRun: false,
    status: 'completed',
    stop: null,
    succeeded: t(2),
    deletedPermanently: t(0),
    deletedNotRecycled: t(0),
    simulated: t(0),
    skipped: t(0),
    failed: t(0),
    notRun: t(0),
    skippedByReason: [],
    space: [],
    recycledNeedsEmptying: true,
    journalComplete: true,
  };
  it('shows succeeded, skipped and failed, and notRun only when present', () => {
    expect(resultRows(base).map((r) => r.key)).toEqual(['succeeded', 'skipped', 'failed']);
    expect(resultRows({ ...base, notRun: t(1) }).map((r) => r.key)).toEqual([
      'succeeded',
      'skipped',
      'failed',
      'notRun',
    ]);
  });
  it('shows simulated for a dry run', () => {
    const rows = resultRows({ ...base, dryRun: true, simulated: t(4) });
    expect(rows[0]).toEqual({ key: 'simulated', items: 4, logical: 40 });
  });
});

describe('groupsOf', () => {
  const g = (ruleId: string, verdict: RuleGroup['verdict'], risk: RuleGroup['risk'], b: number) =>
    ({ ruleId, verdict, risk, tally: { files: 1, logical: b, allocated: b } }) as RuleGroup;
  it('filters by verdict and orders by risk then size', () => {
    const out = groupsOf(
      [
        g('a', 'safeToDelete', 'medium', 5),
        g('b', 'review', 'low', 9),
        g('c', 'safeToDelete', 'low', 1),
        g('d', 'safeToDelete', 'low', 7),
      ],
      'safeToDelete',
    );
    expect(out.map((x) => x.ruleId)).toEqual(['d', 'c', 'a']);
  });
});
