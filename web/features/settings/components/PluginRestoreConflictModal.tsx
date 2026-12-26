import React from 'react';
import { Modal, Button, Tag, Typography } from '@/ui';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import type { PluginConflictItem, PluginConflictPolicy } from '@/services';
import styles from './PluginRestoreConflictModal.module.less';

/** Resolution chosen in the dialog; `ask` only describes the backend default. */
type PluginConflictResolution = Exclude<PluginConflictPolicy, 'ask'>;

interface PluginRestoreConflictModalProps {
  open: boolean;
  conflicts: PluginConflictItem[];
  /** Non-null while a resolution (or cancel) is in flight; every button is locked. */
  busyPolicy: PluginConflictPolicy | 'cancel' | null;
  onCancel: () => void;
  onResolve: (policy: PluginConflictResolution) => void;
}

// Static keys (not template literals) so the i18n key scanner sees every one.
const CONFLICT_KIND_LABEL_KEYS: Record<PluginConflictItem['kind'], string> = {
  managed_plugin: 'settings.backupSettings.pluginConflict.kinds.managedPlugin',
  local_plugin: 'settings.backupSettings.pluginConflict.kinds.localPlugin',
  plugin_auth: 'settings.backupSettings.pluginConflict.kinds.pluginAuth',
  plugin_data: 'settings.backupSettings.pluginConflict.kinds.pluginData',
  task_storage: 'settings.backupSettings.pluginConflict.kinds.taskStorage',
};

const padDatePart = (value: number) => String(value).padStart(2, '0');

/** `YYYY-MM-DD HH:mm` in the machine's local time zone. */
const formatModifiedTime = (epochMs: number | null | undefined): string | null => {
  if (typeof epochMs !== 'number' || !Number.isFinite(epochMs) || epochMs <= 0) {
    return null;
  }
  const date = new Date(epochMs);
  if (Number.isNaN(date.getTime())) {
    return null;
  }
  return `${date.getFullYear()}-${padDatePart(date.getMonth() + 1)}-${padDatePart(date.getDate())} `
    + `${padDatePart(date.getHours())}:${padDatePart(date.getMinutes())}`;
};

/** Version and/or modification time for one side; missing halves are omitted. */
const buildSideDetails = (
  version: string | null | undefined,
  modifiedMs: number | null | undefined,
): string | null => {
  const parts = [version?.trim() || null, formatModifiedTime(modifiedMs)].filter(
    (part): part is string => Boolean(part),
  );
  return parts.length > 0 ? parts.join(' · ') : null;
};

/**
 * Confirmation shown when a restore stops because this machine has plugin
 * content newer than the backup. The backend keeps the prepared restore alive
 * under `sessionToken`; resolving resumes it, cancelling performs no writes.
 */
const PluginRestoreConflictModal: React.FC<PluginRestoreConflictModalProps> = ({
  open,
  conflicts,
  busyPolicy,
  onCancel,
  onResolve,
}) => {
  const { t } = useTranslation();
  const isBusy = busyPolicy !== null;

  return (
    <Modal
      title={t('settings.backupSettings.pluginConflict.title')}
      open={open}
      width={580}
      onCancel={onCancel}
      mask={{ closable: false }}
      keyboard={false}
      footer={(
        <div className={styles.footer}>
          <Button
            onClick={onCancel}
            loading={busyPolicy === 'cancel'}
            disabled={isBusy && busyPolicy !== 'cancel'}
          >
            {t('common.cancel')}
          </Button>
          <Button
            onClick={() => onResolve('keep_local_newer')}
            loading={busyPolicy === 'keep_local_newer'}
            disabled={isBusy && busyPolicy !== 'keep_local_newer'}
          >
            {t('settings.backupSettings.pluginConflict.keepLocalNewer')}
          </Button>
          <Button
            type="primary"
            onClick={() => onResolve('overwrite_with_backup')}
            loading={busyPolicy === 'overwrite_with_backup'}
            disabled={isBusy && busyPolicy !== 'overwrite_with_backup'}
          >
            {t('settings.backupSettings.pluginConflict.overwriteWithBackup')}
          </Button>
        </div>
      )}
    >
      <div className={styles.body}>
        <InlineNotice
          type="warning"
          title={t('settings.backupSettings.pluginConflict.noticeTitle')}
          description={t('settings.backupSettings.pluginConflict.noticeDesc')}
        />
        {conflicts.length > 0 && (
          <div className={styles.conflictList} role="list">
            {conflicts.map((item) => {
              const localDetails = buildSideDetails(item.localVersion, item.localModifiedMs);
              const backupDetails = buildSideDetails(item.backupVersion, item.backupModifiedMs);

              return (
                <div className={styles.conflictItem} role="listitem" key={`${item.kind}:${item.id}`}>
                  <div className={styles.conflictHeader}>
                    <span className={styles.conflictName} title={item.name || item.id}>
                      {item.name || item.id}
                    </span>
                    <Tag className={styles.kindTag}>
                      {t(CONFLICT_KIND_LABEL_KEYS[item.kind])}
                    </Tag>
                  </div>
                  {(localDetails || backupDetails) && (
                    <div className={styles.conflictCompare}>
                      {localDetails && (
                        <span>
                          {t('settings.backupSettings.pluginConflict.sideSummary', {
                            side: t('settings.backupSettings.pluginConflict.localSide'),
                            details: localDetails,
                          })}
                        </span>
                      )}
                      {backupDetails && (
                        <span>
                          {t('settings.backupSettings.pluginConflict.sideSummary', {
                            side: t('settings.backupSettings.pluginConflict.backupSide'),
                            details: backupDetails,
                          })}
                        </span>
                      )}
                    </div>
                  )}
                  {item.targetPath && (
                    <Typography.Text
                      className={styles.conflictPath}
                      ellipsis={{ tooltip: item.targetPath }}
                    >
                      {item.targetPath}
                    </Typography.Text>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </Modal>
  );
};

export default PluginRestoreConflictModal;
