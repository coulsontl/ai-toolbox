/**
 * Shared "an OpenCode process still holds the old config" prompt.
 *
 * OpenCode's background service and desktop app read the config once at
 * startup and keep serving the previous settings until they restart. Every
 * OpenCode surface that writes config goes through this hook, so the check and
 * its wording cannot drift between the direct-save path, prompt edits and the
 * Oh My OpenAgent / Oh My OpenCode Slim apply paths.
 */

import { useCallback, useRef, useState } from 'react';
import { App, Button, Space } from '@/ui';
import { useTranslation } from 'react-i18next';
import {
  getOpenCodeRuntimeStatus,
  restartOpenCodeRuntime,
} from '@/services/opencodeApi';
import { useSettingsStore } from '@/stores';
import {
  describeOpenCodeRuntimeHolders,
  resolveOpenCodeRuntimeRestartAction,
} from '../utils/opencodeRuntimeNotice';

export const useOpenCodeRuntimeNotice = () => {
  const { t } = useTranslation();
  const { notification, message, modal } = App.useApp();
  // Read lazily at call time rather than capturing it in the callback: the mode
  // can change in the settings modal while a page stays mounted.
  const opencodeRuntimeRestartMode = useSettingsStore(
    (state) => state.opencodeRuntimeRestartMode,
  );
  const [manualRestarting, setManualRestarting] = useState(false);
  const manualRestartInFlightRef = useRef(false);

  /**
   * Run the restart and report the outcome. Shared by the confirmed (manual)
   * and `auto` paths so the two cannot report differently.
   */
  const runRestart = useCallback(
    async (holders: { hasService: boolean; hasDesktopApp: boolean }): Promise<boolean> => {
      try {
        await restartOpenCodeRuntime();
        message.success(
          holders.hasService && holders.hasDesktopApp
            ? t('opencode.runtime.bothRestarted')
            : holders.hasDesktopApp
              ? t('opencode.runtime.desktopAppRestarted')
              : t('opencode.runtime.restartSuccess'),
        );
        return true;
      } catch (error) {
        const errorMessage =
          error instanceof Error ? error.message : String(error);
        message.error(t('opencode.runtime.restartFailed', { error: errorMessage }));
        return false;
      }
    },
    [message, t],
  );

  /**
   * Probe the holders and, when one is running, explain that the just-written
   * config is not live yet and offer the restart.
   *
   * The user's `opencodeRuntimeRestartMode` decides whether this prompts,
   * restarts silently, or does nothing (see `resolveOpenCodeRuntimeRestartAction`).
   *
   * Never throws: a failed probe must not turn a successful write into an
   * error in the caller's catch block.
   */
  const notifyIfRuntimeHoldsStaleConfig = useCallback(async () => {
    let status = null;
    try {
      status = await getOpenCodeRuntimeStatus();
    } catch (error) {
      console.error('Failed to probe OpenCode config holders:', error);
      return;
    }
    const action = resolveOpenCodeRuntimeRestartAction(
      status,
      opencodeRuntimeRestartMode,
    );
    if (action === 'none') {
      return;
    }
    const { hasService, hasDesktopApp } = describeOpenCodeRuntimeHolders(
      status?.holders ?? [],
    );

    // `auto`: restart without asking, then report the outcome. A failure here
    // is surfaced, not swallowed — the user chose to skip the prompt, but they
    // still must not be left believing the new config is live.
    if (action === 'auto') {
      console.info(
        'An OpenCode process is holding the previous config; restarting it automatically:',
        status,
      );
      const autoKey = 'opencode-runtime-auto-restart';
      message.loading({
        key: autoKey,
        content: t('opencode.runtime.autoRestarting'),
        duration: 0,
      });
      try {
        await runRestart({ hasService, hasDesktopApp });
      } finally {
        // Destroy only the loading toast; the outcome message has its own
        // (implicit) key and must survive this call.
        message.destroy(autoKey);
      }
      return;
    }

    console.info(
      'An OpenCode process is holding the previous config; prompting to restart it:',
      status,
    );

    const description = hasService && hasDesktopApp
      ? t('opencode.runtime.staleDescriptionBoth')
      : hasDesktopApp
        ? t('opencode.runtime.staleDescriptionDesktop')
        : t('opencode.runtime.staleDescription');
    const title = hasService && hasDesktopApp
      ? t('opencode.runtime.staleTitleBoth')
      : hasDesktopApp
        ? t('opencode.runtime.staleTitleDesktop')
        : t('opencode.runtime.staleTitle');

    const notificationKey = 'opencode-runtime-stale-config';
    notification.info({
      key: notificationKey,
      message: title,
      description,
      duration: 0,
      btn: (
        <Space>
          <Button
            size="small"
            onClick={() => notification.destroy(notificationKey)}
          >
            {t('opencode.runtime.dismiss')}
          </Button>
          <Button
            type="primary"
            size="small"
            onClick={() => {
              modal.confirm({
                title: hasService && hasDesktopApp
                  ? t('opencode.runtime.restartConfirmTitleBoth')
                  : hasDesktopApp
                    ? t('opencode.runtime.restartConfirmTitleDesktop')
                    : t('opencode.runtime.restartConfirmTitle'),
                content: hasDesktopApp
                  ? hasService
                    ? t('opencode.runtime.restartConfirmDescriptionBoth')
                    : t('opencode.runtime.restartConfirmDescriptionDesktop')
                  : t('opencode.runtime.restartConfirmDescription'),
                okText: hasService && hasDesktopApp
                  ? t('opencode.runtime.restartBoth')
                  : hasDesktopApp
                    ? t('opencode.runtime.restartDesktopApp')
                    : t('opencode.runtime.restart'),
                cancelText: t('common.cancel'),
                onOk: async () => {
                  // Drop the prompt either way; the outcome arrives as a
                  // message, so leaving it up would contradict the toast.
                  notification.destroy(notificationKey);
                  await runRestart({ hasService, hasDesktopApp });
                },
              });
            }}
          >
            {hasService && hasDesktopApp
              ? t('opencode.runtime.restartBoth')
              : hasDesktopApp
                ? t('opencode.runtime.restartDesktopApp')
                : t('opencode.runtime.restart')}
          </Button>
        </Space>
      ),
    });
  }, [modal, notification, opencodeRuntimeRestartMode, runRestart, t]);

  /**
   * Probe and ask the user to confirm a manual restart of the OpenCode
   * runtime, regardless of the configured post-write mode.
   */
  const triggerManualRestart = useCallback(async () => {
    if (manualRestartInFlightRef.current) {
      return;
    }
    manualRestartInFlightRef.current = true;
    setManualRestarting(true);

    let status = null;
    try {
      status = await getOpenCodeRuntimeStatus();
    } catch (error) {
      console.error('Failed to probe OpenCode config holders:', error);
      const errorMessage = error instanceof Error ? error.message : String(error);
      message.error(t('opencode.runtime.probeFailed', { error: errorMessage }));
      manualRestartInFlightRef.current = false;
      setManualRestarting(false);
      return;
    }
    if (!status?.running) {
      message.info(t('opencode.runtime.notRunning'));
      manualRestartInFlightRef.current = false;
      setManualRestarting(false);
      return;
    }
    const { hasService, hasDesktopApp } = describeOpenCodeRuntimeHolders(
      status.holders ?? [],
    );
    modal.confirm({
      title: hasService && hasDesktopApp
        ? t('opencode.runtime.restartConfirmTitleBoth')
        : hasDesktopApp
          ? t('opencode.runtime.restartConfirmTitleDesktop')
          : t('opencode.runtime.restartConfirmTitle'),
      content: hasDesktopApp
        ? hasService
          ? t('opencode.runtime.restartConfirmDescriptionBoth')
          : t('opencode.runtime.restartConfirmDescriptionDesktop')
        : t('opencode.runtime.restartConfirmDescription'),
      okText: hasService && hasDesktopApp
        ? t('opencode.runtime.restartBoth')
        : hasDesktopApp
          ? t('opencode.runtime.restartDesktopApp')
          : t('opencode.runtime.restart'),
      cancelText: t('common.cancel'),
      onOk: async () => {
        try {
          await runRestart({ hasService, hasDesktopApp });
        } finally {
          manualRestartInFlightRef.current = false;
          setManualRestarting(false);
        }
      },
      onCancel: () => {
        manualRestartInFlightRef.current = false;
        setManualRestarting(false);
      },
    });
  }, [message, modal, runRestart, t]);

  return {
    notifyIfRuntimeHoldsStaleConfig,
    triggerManualRestart,
    manualRestarting,
  };
};
