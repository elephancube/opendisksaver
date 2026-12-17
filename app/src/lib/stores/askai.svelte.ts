import type { AskItem } from '../askai/question';

let current = $state.raw<AskItem | null>(null);

/** The item the "Ask AI" dialog is open for (null = closed). */
export const askAi = {
  get item(): AskItem | null {
    return current;
  },
  open(item: AskItem): void {
    current = item;
  },
  close(): void {
    current = null;
  },
};
