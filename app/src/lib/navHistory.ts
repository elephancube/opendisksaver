/** Browser-style navigation history of the current folder (pure, immutable). */

export interface NavHistory {
  /** Previously visited folders, oldest first. */
  back: readonly number[];
  /** Folders to return to after going back, nearest last. */
  forward: readonly number[];
  /** Current folder. */
  current: number;
}

/** Entries kept per direction. */
export const MAX_ENTRIES = 100;

export function createHistory(current: number): NavHistory {
  return { back: [], forward: [], current };
}

/** Visits `to`; a visit to the current folder changes nothing. Clears the forward list. */
export function visit(h: NavHistory, to: number): NavHistory {
  if (to === h.current) return h;
  const back = [...h.back, h.current];
  return {
    back: back.length > MAX_ENTRIES ? back.slice(back.length - MAX_ENTRIES) : back,
    forward: [],
    current: to,
  };
}

export const canBack = (h: NavHistory): boolean => h.back.length > 0;
export const canForward = (h: NavHistory): boolean => h.forward.length > 0;

/** Goes to the previous folder; unchanged when there is none. */
export function goBack(h: NavHistory): NavHistory {
  if (!canBack(h)) return h;
  return {
    back: h.back.slice(0, -1),
    forward: [...h.forward, h.current],
    current: h.back[h.back.length - 1]!,
  };
}

/** Goes to the folder left by the last Back; unchanged when there is none. */
export function goForward(h: NavHistory): NavHistory {
  if (!canForward(h)) return h;
  return {
    back: [...h.back, h.current],
    forward: h.forward.slice(0, -1),
    current: h.forward[h.forward.length - 1]!,
  };
}
