import { useCallback, useEffect, useRef, useState } from 'react';
import { App, Button, Space } from '@/ui';
import { useTranslation } from 'react-i18next';
import {
  getDesktopAppStatus,
  restartDesktopApp,
  type DesktopAppId,
  type DesktopAppStatus,
} from '@/services/desktopAppApi';
import { useSettingsStore } from '@/stores';
import {
  shouldConfirmDesktopAppRestart,
  shouldOfferDesktopAppRestart,
} from './desktopAppRestart';
import { openDesktopAppRestartConfirm } from './DesktopAppRestartConfirm';

export interface UseDesktopAppRestartOptions {
  appId: DesktopAppId;
  displayName: string;
  /** Probe status on mount and allow restart prompts. */
  enabled?: boolean;
}

const errorMessage = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

export const useDesktopAppRestart = ({
  appId,
  displayName,
  enabled = true,
}: UseDesktopAppRestartOptions) => {
  const { t } = useTranslation();
  const { notification, message, modal } = App.useApp();
  const [status, setStatus] = useState<DesktopAppStatus | null>(null);
  const [restarting, setRestarting] = useState(false);
  const restartInFlightRef = useRef(false);

  const fetchStatus = useCallback(async (): Promise<DesktopAppStatus> => {
    const nextStatus = await getDesktopAppStatus(appId);
    setStatus(nextStatus);
    return nextStatus;
  }, [appId]);

  useEffect(() => {
    if (!enabled) {
      return;
    }
    let cancelled = false;
    getDesktopAppStatus(appId)
      .then((nextStatus) => {
        if (!cancelled) {
          setStatus(nextStatus);
        }
      })
      .catch((error) => {
        console.error('Failed to probe desktop app status:', error);
      });
    return () => {
      cancelled = true;
    };
  }, [appId, enabled]);

  const performRestart = useCallback(async (): Promise<boolean> => {
    try {
      await restartDesktopApp(appId);
      message.success(t('desktopApp.restarted', { name: displayName }));
      void fetchStatus().catch((error) => {
        console.error('Failed to refresh desktop app status:', error);
      });
      return true;
    } catch (error) {
      message.error(
        t('desktopApp.restartFailed', {
          name: displayName,
          error: errorMessage(error),
        }),
      );
      return false;
    }
  }, [appId, displayName, fetchStatus, message, t]);

  const triggerRestart = useCallback(async () => {
    if (restartInFlightRef.current) {
      return;
    }
    restartInFlightRef.current = true;
    setRestarting(true);
    let handedToModal = false;
    const release = () => {
      restartInFlightRef.current = false;
      setRestarting(false);
    };

    try {
      let current: DesktopAppStatus;
      try {
        current = await fetchStatus();
      } catch (error) {
        message.error(
          t('desktopApp.probeFailed', {
            name: displayName,
            error: errorMessage(error),
          }),
        );
        return;
      }
      if (!current.supported) {
        message.error(t('desktopApp.notSupported', { name: displayName }));
        return;
      }
      if (!current.installed) {
        message.error(t('desktopApp.notInstalled', { name: displayName }));
        return;
      }

      const confirmBefore =
        useSettingsStore.getState().confirmBeforeDesktopAppRestart;
      if (shouldConfirmDesktopAppRestart(current, confirmBefore)) {
        handedToModal = true;
        openDesktopAppRestartConfirm({
          modal,
          title: t('desktopApp.confirmRestartTitle', { name: displayName }),
          description: t('desktopApp.confirmRestartDescription', {
            name: displayName,
          }),
          okText: t('desktopApp.confirmRestartOk', { name: displayName }),
          cancelText: t('common.cancel'),
          includeDontAskAgain: true,
          dontAskAgainLabel: t('desktopApp.dontAskAgain'),
          onConfirm: async () => {
            try {
              await performRestart();
            } finally {
              release();
            }
          },
          onCancel: release,
        });
        return;
      }

      await performRestart();
    } finally {
      if (!handedToModal) {
        release();
      }
    }
  }, [displayName, fetchStatus, message, modal, performRestart, t]);

  const notifyRestartAvailable = useCallback(async () => {
    if (!enabled) {
      return;
    }
    let current: DesktopAppStatus;
    try {
      current = await fetchStatus();
    } catch (error) {
      console.error('Failed to probe desktop app status:', error);
      return;
    }
    if (!shouldOfferDesktopAppRestart(current)) {
      return;
    }
    const notificationKey = `desktop-app-restart-${appId}`;
    notification.info({
      key: notificationKey,
      message: t('desktopApp.restartNoticeTitle', { name: displayName }),
      description: t('desktopApp.restartNoticeDescription', { name: displayName }),
      duration: 0,
      btn: (
        <Space>
          <Button
            size="small"
            onClick={() => notification.destroy(notificationKey)}
          >
            {t('desktopApp.dismiss')}
          </Button>
          <Button
            type="primary"
            size="small"
            onClick={() => {
              notification.destroy(notificationKey);
              void triggerRestart();
            }}
          >
            {t('desktopApp.restartAction', { name: displayName })}
          </Button>
        </Space>
      ),
    });
  }, [appId, displayName, enabled, fetchStatus, notification, t, triggerRestart]);

  const showSuccessWithRestartNotice = useCallback(
    (successMessage: string) => {
      message.success(successMessage);
      void notifyRestartAvailable();
    },
    [message, notifyRestartAvailable],
  );

  return {
    status,
    installed: shouldOfferDesktopAppRestart(status),
    restarting,
    triggerRestart,
    notifyRestartAvailable,
    showSuccessWithRestartNotice,
  };
};
