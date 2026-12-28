/**
 * Pure decisions for desktop app restart prompts.
 *
 * Kept free of React and Tauri imports so the rules can be covered by
 * `node --test` without a browser or backend.
 */

export interface DesktopAppStatusLike {
  supported?: boolean;
  installed?: boolean;
  running?: boolean;
}

export type DesktopRestartConfirmationMode =
  | 'direct'
  | 'confirm'
  | 'confirm-with-dont-ask';

/** Offer a "restart <app>" action after a config rewrite when it is installed. */
export const shouldOfferDesktopAppRestart = (
  status: DesktopAppStatusLike | null | undefined,
): boolean => status?.supported === true && status.installed === true;

/**
 * A standalone desktop-app restart asks for confirmation only when the app is
 * running and the user has not turned the confirmation off.
 */
export const shouldConfirmDesktopAppRestart = (
  status: Pick<DesktopAppStatusLike, 'running'> | null | undefined,
  confirmBeforeDesktopAppRestart: boolean,
): boolean => status?.running === true && confirmBeforeDesktopAppRestart;

/**
 * Confirmation mode for prompts that may restart more than the desktop app
 * (Codex daemon / Antigravity CLI). A background holder always needs its own
 * confirmation because restarting it interrupts sessions; the "don't ask
 * again" checkbox is only shown when the desktop app is involved and the
 * confirmation preference is still on. A desktop-only holder skips the modal
 * once the user has opted out.
 */
export const resolveDesktopAppRestartConfirmation = (
  holders: { hasBackgroundHolder: boolean; hasDesktopApp: boolean },
  confirmBeforeDesktopAppRestart: boolean,
): DesktopRestartConfirmationMode => {
  if (holders.hasBackgroundHolder) {
    return holders.hasDesktopApp && confirmBeforeDesktopAppRestart
      ? 'confirm-with-dont-ask'
      : 'confirm';
  }
  if (holders.hasDesktopApp) {
    return confirmBeforeDesktopAppRestart
      ? 'confirm-with-dont-ask'
      : 'direct';
  }
  return 'direct';
};
