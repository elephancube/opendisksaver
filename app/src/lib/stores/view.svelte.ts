export type ViewName = 'scan' | 'results' | 'settings' | 'history' | 'duplicates';

let current = $state<ViewName>('scan');

/** Current top-level view. */
export const view = {
  get value(): ViewName {
    return current;
  },
  set value(next: ViewName) {
    current = next;
  },
  show(next: ViewName) {
    current = next;
  },
};
