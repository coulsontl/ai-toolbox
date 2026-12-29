import React from 'react';
import { AppButton, InlineNotice, Modal } from '@/ui';
import { listen } from '@tauri-apps/api/event';
import { CalendarCheck, Maximize2, RefreshCw, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  capturePluginTaskBrowser,
  closePluginTaskBrowser,
  openPluginTaskBrowser,
  type PluginTaskBrowserCaptureMode,
  type PluginTaskRunResult,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './TaskOverlays.module.less';

export interface TaskBrowserChangedPayload {
  taskId: string;
  open: boolean;
  captured: boolean;
  success?: boolean;
  message?: string | null;
  error?: string | null;
}

interface TaskBrowserSessionModalProps {
  open: boolean;
  taskId: string | null;
  taskName?: string;
  /** `cookie_only` is used by the config drawer to fill cookies without a check-in. */
  captureMode?: PluginTaskBrowserCaptureMode;
  /** Unsaved form values forwarded to the capture action in `cookie_only` mode. */
  draftValues?: Record<string, unknown> | null;
  onClose: () => void;
  onCaptured?: (result: PluginTaskRunResult) => void | Promise<void>;
  /**
   * Called when the user closes the native browser window directly, so an
   * owner such as the config drawer can refresh after the backend auto-sync.
   */
  onExternalSync?: (payload: TaskBrowserChangedPayload) => void | Promise<void>;
}

type BrowserModalAction = 'primary' | 'checkin' | 'focus' | 'close';

const TaskBrowserSessionModal: React.FC<TaskBrowserSessionModalProps> = ({
  open,
  taskId,
  taskName,
  captureMode = 'status',
  draftValues = null,
  onClose,
  onCaptured,
  onExternalSync,
}) => {
  const { t } = useTranslation();
  const [busyAction, setBusyAction] = React.useState<BrowserModalAction | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const busyRef = React.useRef(false);
  const openRef = React.useRef(open);
  const onCloseRef = React.useRef(onClose);
  const onExternalSyncRef = React.useRef(onExternalSync);
  openRef.current = open;
  onCloseRef.current = onClose;
  onExternalSyncRef.current = onExternalSync;

  React.useEffect(() => {
    if (!open) {
      setError(null);
      setBusyAction(null);
      busyRef.current = false;
    }
  }, [open, taskId]);

  React.useEffect(() => {
    if (!open || !taskId) return undefined;
    let disposed = false;
    let stop: (() => void) | null = null;
    listen<TaskBrowserChangedPayload>('plugin-tasks-browser-changed', (event) => {
      if (disposed || !openRef.current || busyRef.current) return;
      const payload = event.payload;
      if (!payload || payload.taskId !== taskId || payload.open) return;
      if (payload.captured) {
        void Promise.resolve(onExternalSyncRef.current?.(payload)).catch(() => {
          // The global task view listener already reports sync failures.
        });
      }
      onCloseRef.current();
    }).then((unlisten) => {
      if (disposed) unlisten();
      else stop = unlisten;
    }).catch(() => {
      // The desktop event bridge is optional in browser previews.
    });
    return () => {
      disposed = true;
      stop?.();
    };
  }, [open, taskId]);

  const cookieOnly = captureMode === 'cookie_only';

  const handleCapture = async (mode: PluginTaskBrowserCaptureMode) => {
    if (!taskId || busyAction) return;
    const action: BrowserModalAction = mode === 'checkin' ? 'checkin' : 'primary';
    busyRef.current = true;
    setBusyAction(action);
    setError(null);
    try {
      const result = mode === 'cookie_only'
        ? await capturePluginTaskBrowser(taskId, 'cookie_only', true, draftValues ?? null)
        : await capturePluginTaskBrowser(taskId, mode, true);
      await onCaptured?.(result);
      onClose();
    } catch (captureError) {
      setError(formatPluginError(captureError));
    } finally {
      busyRef.current = false;
      setBusyAction(null);
    }
  };

  const handleFocusWindow = async () => {
    if (!taskId || busyAction) return;
    busyRef.current = true;
    setBusyAction('focus');
    setError(null);
    try {
      await openPluginTaskBrowser(taskId);
    } catch (focusError) {
      setError(formatPluginError(focusError));
    } finally {
      busyRef.current = false;
      setBusyAction(null);
    }
  };

  const handleCloseOnly = async () => {
    if (!taskId || busyAction) return;
    busyRef.current = true;
    setBusyAction('close');
    setError(null);
    try {
      await closePluginTaskBrowser(taskId, false);
      onClose();
    } catch (closeError) {
      setError(formatPluginError(closeError));
    } finally {
      busyRef.current = false;
      setBusyAction(null);
    }
  };

  return (
    <Modal
      open={open && Boolean(taskId)}
      centered
      width="min(480px, 92vw)"
      rootClassName={styles.modalRoot}
      title={taskName
        ? t('plugins.tasks.browser.sessionTitleWithTask', { name: taskName })
        : t('plugins.tasks.browser.sessionTitle')}
      closable={!busyAction}
      keyboard={!busyAction}
      mask={{ closable: !busyAction }}
      onCancel={busyAction ? undefined : onClose}
      footer={null}
    >
      <div className={styles.browserModalContent}>
        <InlineNotice
          type="info"
          title={t('plugins.tasks.browser.sessionNoticeTitle')}
          description={t('plugins.tasks.browser.sessionNoticeDescription')}
        />
        {error ? (
          <InlineNotice
            type="error"
            title={t('plugins.tasks.browser.actionFailed', { error })}
          />
        ) : null}
        <div className={styles.browserModalActions}>
          <AppButton
            variant="primary"
            size="md"
            loading={busyAction === 'primary'}
            disabled={Boolean(busyAction) && busyAction !== 'primary'}
            icon={<RefreshCw size={14} aria-hidden="true" />}
            onClick={() => void handleCapture(cookieOnly ? 'cookie_only' : 'status')}
          >
            {cookieOnly
              ? t('plugins.tasks.browser.syncCookieOnly')
              : t('plugins.tasks.browser.syncStatus')}
          </AppButton>
          {!cookieOnly ? (
            <AppButton
              variant="default"
              size="md"
              loading={busyAction === 'checkin'}
              disabled={Boolean(busyAction) && busyAction !== 'checkin'}
              icon={<CalendarCheck size={14} aria-hidden="true" />}
              onClick={() => void handleCapture('checkin')}
            >
              {t('plugins.tasks.browser.syncCheckin')}
            </AppButton>
          ) : null}
        </div>
        <div className={styles.browserModalSecondaryActions}>
          <AppButton
            variant="ghost"
            size="sm"
            loading={busyAction === 'focus'}
            disabled={Boolean(busyAction) && busyAction !== 'focus'}
            icon={<Maximize2 size={13} aria-hidden="true" />}
            onClick={() => void handleFocusWindow()}
          >
            {t('plugins.tasks.browser.focusWindow')}
          </AppButton>
          <AppButton
            variant="ghost"
            size="sm"
            loading={busyAction === 'close'}
            disabled={Boolean(busyAction) && busyAction !== 'close'}
            icon={<X size={13} aria-hidden="true" />}
            onClick={() => void handleCloseOnly()}
          >
            {t('plugins.tasks.browser.closeOnly')}
          </AppButton>
        </div>
      </div>
    </Modal>
  );
};

export default TaskBrowserSessionModal;
