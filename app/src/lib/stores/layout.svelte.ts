import { DEFAULT_RATIO } from '../splitter';

let ratio = $state(DEFAULT_RATIO);

/** Results-screen layout kept for the session (not persisted). */
export const layout = {
  /** Share of the width given to the folder tree; the treemap gets the rest. */
  get splitRatio(): number {
    return ratio;
  },
  set splitRatio(next: number) {
    ratio = next;
  },
};
