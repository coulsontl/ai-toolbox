import React from 'react';
import { Input, Modal } from '@/ui';
import { FileCode2, FolderOpen } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import { installPlugin, type InstalledPluginRecord } from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  detectPluginInstallSourceType,
  normalizePluginInstallSpec,
  type PluginInstallSourceType,
} from '../utils/pluginInstallSpec';
import styles from './PluginModals.module.less';

interface PluginInstallModalProps {
  open: boolean;
  /** A package a plugin page asked to install; the reader still confirms. */
  initialSpec?: string;
  onClose: () => void;
  onInstalled: (record: InstalledPluginRecord) => void;
}

const PluginInstallModal: React.FC<PluginInstallModalProps> = ({
  open,
  initialSpec = '',
  onClose,
  onInstalled,
}) => {
  const { t } = useTranslation();
  const [sourceType, setSourceType] = React.useState<PluginInstallSourceType>('npm');
  const [spec, setSpec] = React.useState('');
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) return;
    setSourceType(detectPluginInstallSourceType(initialSpec));
    setSpec(initialSpec);
    setBusy(false);
    setError(null);
  }, [initialSpec, open]);

  const sourceLabels: Record<PluginInstallSourceType, string> = {
    npm: t('plugins.installModal.sourceNpm'),
    github: t('plugins.installModal.sourceGithub'),
    local: t('plugins.installModal.sourceLocal'),
  };

  const placeholder = sourceType === 'npm'
    ? t('plugins.installModal.npmPlaceholder')
    : sourceType === 'github'
      ? t('plugins.installModal.githubPlaceholder')
      : t('plugins.installModal.localPlaceholder');

  const normalizeSpec = (): string => normalizePluginInstallSpec(sourceType, spec);

  const choosePath = async (directory: boolean) => {
    const selected = await openDialog({
      multiple: false,
      directory,
      filters: directory
        ? undefined
        : [{ name: 'Middleware', extensions: ['js', 'mjs', 'cjs'] }],
    });
    if (typeof selected === 'string') {
      setSpec(selected);
      setError(null);
    }
  };

  const handleSubmit = async () => {
    if (!spec.trim()) {
      setError(t('plugins.installModal.specRequired'));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const record = await installPlugin(normalizeSpec());
      onInstalled(record);
    } catch (installError) {
      setError(
        t('plugins.installModal.failed', { error: formatPluginError(installError) }),
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open={open}
      title={t('plugins.installModal.title')}
      width={600}
      okText={t('plugins.installModal.install')}
      cancelText={t('common.cancel')}
      confirmLoading={busy}
      okButtonProps={{ disabled: busy }}
      mask={{ closable: !busy }}
      // Can be opened from a plugin panel embedded in
      // PluginProviderDetailDrawer; this modal is rendered at page level, so
      // it needs an explicit z-index above the drawer's default (1000).
      zIndex={1100}
      onOk={() => void handleSubmit()}
      onCancel={onClose}
    >
      <div className={styles.content}>
        <div className={styles.sectionCard}>
          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.installModal.sourceType')}
            </span>
            <div className={styles.formControl}>
              <SegmentedTabs
                value={sourceType}
                ariaLabel={t('plugins.installModal.sourceType')}
                options={(['npm', 'github', 'local'] as PluginInstallSourceType[]).map((type) => ({
                  value: type,
                  label: sourceLabels[type],
                }))}
                disabled={busy}
                onChange={(type) => {
                  setSourceType(type);
                  setSpec('');
                  setError(null);
                }}
              />
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.installModal.spec')}
            </span>
            <div className={styles.formControl}>
              <Input
                value={spec}
                onChange={(event) => setSpec(event.target.value)}
                placeholder={placeholder}
                disabled={busy}
                onPressEnter={() => void handleSubmit()}
                className={styles.formControlInput}
              />
              {sourceType === 'local' ? (
                <>
                  <button
                    type="button"
                    className={styles.actionButton}
                    disabled={busy}
                    onClick={() => void choosePath(true)}
                  >
                    <FolderOpen size={14} aria-hidden="true" />
                    <span>{t('plugins.installModal.browseFolder')}</span>
                  </button>
                  <button
                    type="button"
                    className={styles.actionButton}
                    disabled={busy}
                    onClick={() => void choosePath(false)}
                  >
                    <FileCode2 size={14} aria-hidden="true" />
                    <span>{t('plugins.installModal.browseFile')}</span>
                  </button>
                </>
              ) : null}
            </div>
          </div>

          <p className={styles.sectionHint}>{t('plugins.installModal.hint')}</p>
          {error ? <div className={styles.formError}>{error}</div> : null}
        </div>
      </div>
    </Modal>
  );
};

export default PluginInstallModal;
