export type DialogName = 'settings' | 'help';

let current = $state<DialogName | null>(null);

/** Which header dialog is open. Opening one never changes the current view. */
export const dialogs = {
  get open(): DialogName | null {
    return current;
  },
  show(name: DialogName) {
    current = name;
  },
  close() {
    current = null;
  },
};
