/**
 * Antigravity "old process still holds the previous account/config" prompt.
 *
 * Antigravity reads credentials and config when a process starts. Two kinds of
 * process keep the old state: the CLI's `agy` / `agy acp` sessions and the
 * Antigravity desktop app. An old `agy` session is especially dangerous on an
 * account switch: when its token auto-renews it writes the previous account
 * back into the system credential store, overwriting the account just applied.
 *
 * Every Antigravity surface that switches an account or rewrites the config
 * goes through this hook, so the probe, the prompt and the outcome wording
 * cannot drift between the account path and the provider/config path.
 */

import { useCallback } from 'react';
import { App, Button, Space } from 'antd';
import { useTranslation } from 'react-i18next';
import {
  getAntigravityProcessStatus,
  restartAntigravityProcesses,
  type AgentOfficialApplyResult,
  type AntigravityProcessStatus,
} from '@/services/pluginAgentsApi';
import { useSettingsStore } from '@/stores';
import { resolveAntigravityProcessRestartAction } from '@/utils/antigravityProcessRestartMode';

const NOTIFICATION_KEY = 'antigravity-stale-processes';
const AUTO_RESTART_TOAST_KEY = 'antigravity-process-auto-restart';

/** The two process families; both can be running independently. */
type ProcessHolderPair = {
  cliRunning: boolean;
  desktopRunning: boolean;
};

export interface UseAntigravityProcessNoticeOptions {
  agentId: string;
  /** Only the managed Antigravity driver owns `agy` / desktop processes. */
  enabled: boolean;
}

export function useAntigravityProcessNotice({
  agentId,
  enabled,
}: UseAntigravityProcessNoticeOptions) {
  const { t } = useTranslation();
  const { notification, message, modal } = App.useApp();
  // Read lazily at call time rather than capturing it in the callback: the mode
  // can change in the settings modal while a page stays mounted.
  const antigravityProcessRestartMode = useSettingsStore(
    (state) => state.antigravityProcessRestartMode,
  );

  /**
   * Run the stop/restart and report the outcome. Shared by the confirmed
   * (manual) and `auto` paths so the two cannot report differently.
   */
  const runProcessRestart = useCallback(async (status: ProcessHolderPair) => {
    console.info(
      'Ending or restarting Antigravity processes holding the previous state:',
      status,
    );
    try {
      const result = await restartAntigravityProcesses(agentId);
      if (result.cliRunning || result.desktopRunning) {
        // Some process survived (or the desktop app relaunched into the old
        // state); the user has to finish the job manually.
        message.warning(t('agentCli.antigravityProcess.restartLeftover'), 6);
        return;
      }
      if (result.cliStopped && result.desktopRestarted) {
        message.success(t('agentCli.antigravityProcess.restartCliStoppedDesktopRestarted'));
      } else if (result.cliStopped) {
        message.success(t('agentCli.antigravityProcess.restartCliStopped'));
      } else if (result.desktopRestarted) {
        message.success(t('agentCli.antigravityProcess.restartDesktopRestarted'));
      } else {
        message.success(t('common.success'));
      }
    } catch (error) {
      const errorMessage = error instanceof Error ? error.message : String(error);
      message.error(t('agentCli.antigravityProcess.restartFailed', { error: errorMessage }));
    }
  }, [agentId, message, t]);

  /**
   * Explain stale processes and offer the stop/restart action. The copy names
   * exactly what is running (CLI only / desktop only / both), because the
   * backend treats the two families differently and the account-switch case
   * carries the credential-overwrite warning.
   */
  const showStaleProcessNotification = useCallback((
    status: ProcessHolderPair,
    reason: 'account' | 'config',
  ) => {
    const hasCli = status.cliRunning;
    const hasDesktop = status.desktopRunning;

    const title = reason === 'account'
      ? hasCli && hasDesktop
        ? t('agentCli.antigravityProcess.staleTitleBothAccount')
        : hasDesktop
          ? t('agentCli.antigravityProcess.staleTitleDesktopAccount')
          : t('agentCli.antigravityProcess.staleTitleCliAccount')
      : hasCli && hasDesktop
        ? t('agentCli.antigravityProcess.staleTitleBoth')
        : hasDesktop
          ? t('agentCli.antigravityProcess.staleTitleDesktop')
          : t('agentCli.antigravityProcess.staleTitleCli');

    const description = reason === 'account'
      ? hasCli && hasDesktop
        ? t('agentCli.antigravityProcess.staleDescriptionBothAccount')
        : hasDesktop
          ? t('agentCli.antigravityProcess.staleDescriptionDesktopAccount')
          : t('agentCli.antigravityProcess.staleDescriptionCliAccount')
      : hasCli && hasDesktop
        ? t('agentCli.antigravityProcess.staleDescriptionBoth')
        : hasDesktop
          ? t('agentCli.antigravityProcess.staleDescriptionDesktop')
          : t('agentCli.antigravityProcess.staleDescriptionCli');

    const actionLabel = hasCli && hasDesktop
      ? t('agentCli.antigravityProcess.stopCliAndRestartDesktop')
      : hasDesktop
        ? t('agentCli.antigravityProcess.restartDesktop')
        : t('agentCli.antigravityProcess.stopCli');

    const confirmDescription = hasCli && hasDesktop
      ? t('agentCli.antigravityProcess.confirmDescriptionBoth')
      : hasDesktop
        ? t('agentCli.antigravityProcess.confirmDescriptionDesktop')
        : t('agentCli.antigravityProcess.confirmDescriptionCli');

    notification.info({
      key: NOTIFICATION_KEY,
      message: title,
      description,
      duration: 0,
      btn: (
        <Space>
          <Button
            size="small"
            onClick={() => notification.destroy(NOTIFICATION_KEY)}
          >
            {t('agentCli.antigravityProcess.dismiss')}
          </Button>
          <Button
            type="primary"
            size="small"
            onClick={() => {
              modal.confirm({
                title: t('agentCli.antigravityProcess.confirmTitle'),
                content: confirmDescription,
                okText: actionLabel,
                cancelText: t('common.cancel'),
                onOk: async () => {
                  // Drop the prompt either way; the outcome arrives as a
                  // message, so leaving it up would contradict the toast.
                  notification.destroy(NOTIFICATION_KEY);
                  await runProcessRestart(status);
                },
              });
            }}
          >
            {actionLabel}
          </Button>
        </Space>
      ),
    });
  }, [modal, notification, runProcessRestart, t]);

  /**
   * Probe the holders after a provider apply / config write and follow the
   * user's mode. Never throws: a failed probe must not turn a successful apply
   * into an error in the caller's flow.
   */
  const notifyIfProcessesHoldStaleState = useCallback(async () => {
    if (!enabled) {
      return;
    }
    let status: AntigravityProcessStatus | null = null;
    try {
      status = await getAntigravityProcessStatus(agentId);
    } catch (error) {
      // A probe failure is not evidence of stale state; the write succeeded.
      console.error('Failed to probe Antigravity processes:', error);
      return;
    }
    const action = resolveAntigravityProcessRestartAction(
      status,
      antigravityProcessRestartMode,
    );
    if (action === 'none' || !status) {
      return;
    }

    // `auto`: restart without asking, then report the outcome.
    if (action === 'auto') {
      console.info(
        'An Antigravity process is holding the previous state; restarting it automatically:',
        status,
      );
      // The backend can take seconds while processes exit and relaunch; hold a
      // loading toast for the duration instead of leaving the UI silent.
      message.loading({
        key: AUTO_RESTART_TOAST_KEY,
        content: t('agentCli.antigravityProcess.autoRestarting'),
        duration: 0,
      });
      try {
        await runProcessRestart(status);
      } finally {
        // Destroy only the loading toast; the outcome message has its own
        // (implicit) key and must survive this call.
        message.destroy(AUTO_RESTART_TOAST_KEY);
      }
      return;
    }

    console.info(
      'An Antigravity process is holding the previous state; prompting to restart it:',
      status,
    );
    showStaleProcessNotification(status, 'config');
  }, [
    agentId,
    antigravityProcessRestartMode,
    enabled,
    message,
    runProcessRestart,
    showStaleProcessNotification,
    t,
  ]);

  /**
   * Report an official-account switch. The backend has already applied the
   * user's mode around the credential write (`auto` pre-stops and restarts),
   * so this only reports the outcome — and, in `prompt` mode, raises the stale
   * notification when a process survived.
   */
  const handleAccountSwitchProcessOutcome = useCallback(
    (result: AgentOfficialApplyResult) => {
      // Non-Antigravity managed agents and `off` keep the plain success toast.
      if (!enabled || antigravityProcessRestartMode === 'off') {
        message.success(t('common.success'));
        return;
      }
      if (result.cliRunning || result.desktopRunning) {
        if (antigravityProcessRestartMode === 'auto') {
          message.warning(t('agentCli.antigravityProcess.restartLeftover'), 6);
          return;
        }
        message.success(t('common.success'));
        showStaleProcessNotification(
          { cliRunning: result.cliRunning, desktopRunning: result.desktopRunning },
          'account',
        );
        return;
      }
      if (result.cliStopped && result.desktopRestarted) {
        message.success(t('agentCli.antigravityProcess.restartCliStoppedDesktopRestarted'));
      } else if (result.cliStopped) {
        message.success(t('agentCli.antigravityProcess.restartCliStopped'));
      } else if (result.desktopRestarted) {
        message.success(t('agentCli.antigravityProcess.restartDesktopRestarted'));
      } else {
        message.success(t('common.success'));
      }
    },
    [
      antigravityProcessRestartMode,
      enabled,
      message,
      showStaleProcessNotification,
      t,
    ],
  );

  return {
    notifyIfProcessesHoldStaleState,
    handleAccountSwitchProcessOutcome,
  };
}
