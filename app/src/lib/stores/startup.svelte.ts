import { api, type StartupReport } from '../api';

let report = $state<StartupReport | null>(null);

/**
 * Operations of earlier launches that ended abnormally (spec 10.4). Loaded once at startup;
 * acknowledged (and hidden) when the user dismisses the notice or opens the history.
 */
export const startupNotice = {
  get report(): StartupReport | null {
    return report;
  },
  get visible(): boolean {
    return (report?.incomplete.length ?? 0) > 0;
  },
  async load(): Promise<void> {
    report = await api.historyStartupReport();
  },
  /** Marks every reported operation as seen. Hidden at once; a failed write is retried next launch. */
  async acknowledge(): Promise<void> {
    const ids = report?.incomplete.map((o) => o.id) ?? [];
    if (ids.length === 0) return;
    report = report ? { ...report, incomplete: [] } : null;
    await api.historyAcknowledge(ids);
  },
};
