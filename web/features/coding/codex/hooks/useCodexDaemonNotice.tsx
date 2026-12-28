/**
 * Shared "a Codex process still holds the old config" prompt (issue #443).
 *
 * Codex reads `config.toml` / `auth.json` once when an app-server starts. Two
 * kinds of process keep one alive — the CLI's background daemon and the ChatGPT
 * desktop app — and both serve the previous provider until they restart.
 *
 * Every Codex surface that applies a provider or an official account goes
 * through this hook, so the check and its wording cannot drift between the
 * direct-apply path, the official-account path and the gateway paths.
 */

import { useCallback, useRef, useState } from 'react';
import { App, Button, Space } from '@/ui';
import { useTranslation } from 'react-i18next';
import { getCodexDaemonStatus, restartCodexDaemon } from '@/services/codexApi';
import { useSettingsStore } from '@/stores';
import {
  openDesktopAppRestartConfirm,
  resolveDesktopAppRestartConfirmation,
} from '@/features/coding/shared/desktopAppRestart';
import {
  describeCodexDaemonHolders,
  resolveCodexDaemonRestartAction,
} from '../utils/codexDaemonNotice';

export const useCodexDaemonNotice = () => {
  const { t } = useTranslation();
  const { notification, message, modal } = App.useApp();
  // Read lazily at call time rather than capturing it in the callback: the mode
  // can change in the settings modal while a page stays mounted.
  const codexDaemonRestartMode = useSettingsStore(
    (state) => state.codexDaemonRestartMode,
  );
  const [manualRestarting, setManualRestarting] = useState(false);
  const manualRestartInFlightRef = useRef(false);

  const describeRestartCopy = useCallback(
    (hasDaemon: boolean, hasDesktopApp: boolean) => ({
      title:
        hasDaemon && hasDesktopApp
          ? t('codex.daemon.restartConfirmTitleBoth')
          : hasDesktopApp
            ? t('codex.daemon.restartConfirmTitleDesktop')
            : t('codex.daemon.restartConfirmTitle'),
      description:
        hasDaemon && hasDesktopApp
          ? t('codex.daemon.restartConfirmDescriptionBoth')
          : hasDesktopApp
            ? t('codex.daemon.restartConfirmDescriptionDesktop')
            : t('codex.daemon.restartConfirmDescription'),
      okText:
        hasDaemon && hasDesktopApp
          ? t('codex.daemon.restartBoth')
          : hasDesktopApp
            ? t('codex.daemon.restartDesktopApp')
            : t('codex.daemon.restart'),
    }),
    [t],
  );

  /**
   * Run the restart and report the outcome. Shared by the confirmed (manual)
   * and `auto` paths so the two cannot report differently.
   */
  const runRestart = useCallback(
    async (holders: { hasDaemon: boolean; hasDesktopApp: boolean }): Promise<boolean> => {
      try {
        await restartCodexDaemon();
        message.success(
          holders.hasDaemon && holders.hasDesktopApp
            ? t('codex.daemon.bothRestarted')
            : holders.hasDesktopApp
              ? t('codex.daemon.desktopAppRestarted')
              : t('codex.daemon.restartSuccess'),
        );
        return true;
      } catch (error) {
        const errorMessage =
          error instanceof Error ? error.message : String(error);
        message.error(t('codex.daemon.restartFailed', { error: errorMessage }));
        return false;
      }
    },
    [message, t],
  );

  /**
   * Probe the holders and, when one is running, explain that the just-applied
   * config is not live yet and offer the restart.
   *
   * The user's `codexDaemonRestartMode` decides whether this prompts, restarts
   * silently, or does nothing (see `resolveCodexDaemonRestartAction`).
   *
   * Never throws: a failed probe must not turn a successful apply into an
   * error in the caller's catch block.
   */
  const notifyIfDaemonHoldsStaleConfig = useCallback(async () => {
    let status = null;
    try {
      status = await getCodexDaemonStatus();
    } catch (error) {
      console.error('Failed to probe Codex config holders:', error);
      return;
    }
    const action = resolveCodexDaemonRestartAction(
      status,
      codexDaemonRestartMode,
    );
    if (action === 'none') {
      return;
    }
    const { hasDaemon, hasDesktopApp } = describeCodexDaemonHolders(
      status?.holders ?? [],
    );

    // `auto`: restart without asking, then report the outcome. A failure here
    // is surfaced, not swallowed — the user chose to skip the prompt, but they
    // still must not be left believing the new config is live.
    if (action === 'auto') {
      console.info(
        'A Codex process is holding the previous config; restarting it automatically:',
        status,
      );
      // The backend bounds this (8s waiting for the desktop app to exit, 60s
      // for the daemon), but it can still take seconds with no other feedback,
      // which reads as a frozen UI. Hold a loading toast for the duration.
      const autoKey = 'codex-daemon-auto-restart';
      message.loading({
        key: autoKey,
        content: t('codex.daemon.autoRestarting'),
        duration: 0,
      });
      try {
        await runRestart({ hasDaemon, hasDesktopApp });
      } finally {
        // Destroy only the loading toast; the outcome message has its own
        // (implicit) key and must survive this call.
        message.destroy(autoKey);
      }
      return;
    }

    console.info(
      'A Codex process is holding the previous config; prompting to restart it:',
      status,
    );

    // The body names what the restart will actually touch: the desktop app is
    // terminated and relaunched, which drops any conversation open inside it.
    const description = hasDaemon && hasDesktopApp
      ? t('codex.daemon.staleDescriptionBoth')
      : hasDesktopApp
        ? t('codex.daemon.staleDescriptionDesktop')
        : t('codex.daemon.staleDescription');

    const notificationKey = 'codex-daemon-stale-config';
    notification.info({
      key: notificationKey,
      message: hasDaemon && hasDesktopApp
        ? t('codex.daemon.staleTitleBoth')
        : hasDesktopApp
          ? t('codex.daemon.staleTitleDesktop')
          : t('codex.daemon.staleTitle'),
      description,
      duration: 0,
      btn: (
        <Space>
          <Button
            size="small"
            onClick={() => notification.destroy(notificationKey)}
          >
            {t('codex.daemon.dismiss')}
          </Button>
          <Button
            type="primary"
            size="small"
            onClick={() => {
              const confirmBefore =
                useSettingsStore.getState().confirmBeforeDesktopAppRestart;
              const confirmationMode = resolveDesktopAppRestartConfirmation(
                { hasBackgroundHolder: hasDaemon, hasDesktopApp },
                confirmBefore,
              );
              if (confirmationMode === 'direct') {
                notification.destroy(notificationKey);
                void runRestart({ hasDaemon, hasDesktopApp });
                return;
              }
              const copy = describeRestartCopy(hasDaemon, hasDesktopApp);
              openDesktopAppRestartConfirm({
                modal,
                title: copy.title,
                description: copy.description,
                okText: copy.okText,
                cancelText: t('common.cancel'),
                includeDontAskAgain: confirmationMode === 'confirm-with-dont-ask',
                dontAskAgainLabel: t('desktopApp.dontAskAgain'),
                onConfirm: async () => {
                  // Drop the prompt either way; the outcome arrives as a
                  // message, so leaving it up would contradict the toast.
                  notification.destroy(notificationKey);
                  await runRestart({ hasDaemon, hasDesktopApp });
                },
              });
            }}
          >
            {hasDaemon && hasDesktopApp
              ? t('codex.daemon.restartBoth')
              : hasDesktopApp
                ? t('codex.daemon.restartDesktopApp')
                : t('codex.daemon.restart')}
          </Button>
        </Space>
      ),
    });
  }, [
    codexDaemonRestartMode,
    describeRestartCopy,
    modal,
    notification,
    runRestart,
    t,
  ]);

  /**
   * Probe and ask the user to confirm a manual restart of Codex, regardless of
   * the configured post-apply mode.
   */
  const triggerManualRestart = useCallback(async () => {
    if (manualRestartInFlightRef.current) {
      return;
    }
    manualRestartInFlightRef.current = true;
    setManualRestarting(true);

    let status = null;
    try {
      status = await getCodexDaemonStatus();
    } catch (error) {
      console.error('Failed to probe Codex config holders:', error);
      const errorMessage = error instanceof Error ? error.message : String(error);
      message.error(t('codex.daemon.probeFailed', { error: errorMessage }));
      manualRestartInFlightRef.current = false;
      setManualRestarting(false);
      return;
    }
    if (!status?.running) {
      message.info(t('codex.daemon.notRunning'));
      manualRestartInFlightRef.current = false;
      setManualRestarting(false);
      return;
    }
    const { hasDaemon, hasDesktopApp } = describeCodexDaemonHolders(
      status.holders ?? [],
    );
    const releaseManualRestart = () => {
      manualRestartInFlightRef.current = false;
      setManualRestarting(false);
    };
    const confirmBefore =
      useSettingsStore.getState().confirmBeforeDesktopAppRestart;
    const confirmationMode = resolveDesktopAppRestartConfirmation(
      { hasBackgroundHolder: hasDaemon, hasDesktopApp },
      confirmBefore,
    );
    if (confirmationMode === 'direct') {
      try {
        await runRestart({ hasDaemon, hasDesktopApp });
      } finally {
        releaseManualRestart();
      }
      return;
    }
    const copy = describeRestartCopy(hasDaemon, hasDesktopApp);
    openDesktopAppRestartConfirm({
      modal,
      title: copy.title,
      description: copy.description,
      okText: copy.okText,
      cancelText: t('common.cancel'),
      includeDontAskAgain: confirmationMode === 'confirm-with-dont-ask',
      dontAskAgainLabel: t('desktopApp.dontAskAgain'),
      onConfirm: async () => {
        try {
          await runRestart({ hasDaemon, hasDesktopApp });
        } finally {
          releaseManualRestart();
        }
      },
      onCancel: releaseManualRestart,
    });
  }, [describeRestartCopy, message, modal, runRestart, t]);

  return {
    notifyIfDaemonHoldsStaleConfig,
    triggerManualRestart,
    manualRestarting,
  };
};
