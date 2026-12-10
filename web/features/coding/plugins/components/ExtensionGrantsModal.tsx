import React from 'react';
import { App, Modal, Spin } from 'antd';
import { Check, FolderLock, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  approvePluginDeclaredFsRoot,
  listPluginDeclaredFsRoots,
  listPluginExtensionGrants,
  revokePluginExtensionGrant,
  type DeclaredFsRootStatus,
  type ExtensionFsGrant,
  type InstalledPluginRecord,
} from '@/services';
import InlineNotice from '@/components/common/InlineNotice';
import {
  formatPluginError,
  pickLocalizedText,
} from '../utils/pluginFormatters';
import styles from './ExtensionGrantsModal.module.less';

interface ExtensionGrantsModalProps {
  open: boolean;
  plugin: InstalledPluginRecord | null;
  onClose: () => void;
  onChanged?: () => void;
}

const kindLabel = (kind: string, t: (key: string) => string) =>
  kind === 'file' ? t('plugins.grants.kindFile') : t('plugins.grants.kindDir');

const modeLabel = (mode: string, t: (key: string) => string) =>
  mode === 'readwrite' ? t('plugins.grants.modeReadWrite') : t('plugins.grants.modeRead');

/**
 * Review the declared and user-picked filesystem grants of one extension.
 *
 * Declared roots are presets the package asks for; picked grants were chosen by
 * the reader through a system dialog. Both are stored by the Rust host and can
 * be revoked here.
 */
const ExtensionGrantsModal: React.FC<ExtensionGrantsModalProps> = ({
  open,
  plugin,
  onClose,
  onChanged,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const [declaredRoots, setDeclaredRoots] = React.useState<DeclaredFsRootStatus[]>([]);
  const [grants, setGrants] = React.useState<ExtensionFsGrant[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [busyKey, setBusyKey] = React.useState<string | null>(null);
  const requestSeqRef = React.useRef(0);

  const load = React.useCallback(async (silent = false) => {
    if (!plugin) {
      return;
    }
    const requestId = requestSeqRef.current + 1;
    requestSeqRef.current = requestId;
    if (!silent) {
      setLoading(true);
    }
    const [rootsResult, grantsResult] = await Promise.allSettled([
      listPluginDeclaredFsRoots(plugin.id),
      listPluginExtensionGrants(plugin.id),
    ]);
    if (requestSeqRef.current !== requestId) {
      return;
    }
    if (rootsResult.status === 'fulfilled') {
      setDeclaredRoots(rootsResult.value);
    }
    if (grantsResult.status === 'fulfilled') {
      setGrants(grantsResult.value);
    }
    const failure = [rootsResult, grantsResult].find(
      (result): result is PromiseRejectedResult => result.status === 'rejected',
    );
    setError(failure ? formatPluginError(failure.reason) : null);
    setLoading(false);
  }, [plugin]);

  React.useEffect(() => {
    if (!open || !plugin) {
      return;
    }
    setDeclaredRoots([]);
    setGrants([]);
    setError(null);
    setBusyKey(null);
    void load();
  }, [load, open, plugin]);

  const handleApprove = async (root: DeclaredFsRootStatus) => {
    if (!plugin) {
      return;
    }
    setBusyKey(`approve:${root.id}`);
    try {
      const grant = await approvePluginDeclaredFsRoot(plugin.id, root.id);
      message.success(
        t('plugins.grants.approveSuccess', { path: grant.label || grant.path }),
      );
      await load(true);
      onChanged?.();
    } catch (approveError) {
      message.error(
        t('plugins.grants.approveFailed', {
          error: formatPluginError(approveError),
        }),
      );
    } finally {
      setBusyKey(null);
    }
  };

  const handleRevoke = async (grantId: string) => {
    if (!plugin) {
      return;
    }
    setBusyKey(`revoke:${grantId}`);
    try {
      await revokePluginExtensionGrant(plugin.id, grantId);
      message.success(t('plugins.grants.revokeSuccess'));
      await load(true);
      onChanged?.();
    } catch (revokeError) {
      message.error(
        t('plugins.grants.revokeFailed', {
          error: formatPluginError(revokeError),
        }),
      );
    } finally {
      setBusyKey(null);
    }
  };

  const rootLabel = (root: DeclaredFsRootStatus) =>
    pickLocalizedText(root.labels, root.label || root.id, i18n.language);

  const grantLabel = (grant: ExtensionFsGrant) => grant.label || grant.path;

  return (
    <Modal
      open={open}
      title={t('plugins.grants.title', {
        name: plugin?.displayName || plugin?.packageName || '',
      })}
      width={700}
      footer={null}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <InlineNotice type="info" title={t('plugins.grants.intro')} />
        {error ? (
          <InlineNotice
            type="error"
            title={t('plugins.grants.loadFailed', { error })}
            action={(
              <button
                type="button"
                className={styles.linkButton}
                onClick={() => void load()}
              >
                {t('plugins.grants.refresh')}
              </button>
            )}
          />
        ) : null}

        {loading ? (
          <div className={styles.loading}>
            <Spin size="small" />
            <span>{t('common.loading')}</span>
          </div>
        ) : (
          <>
            <section className={styles.sectionCard}>
              <header className={styles.sectionHeader}>
                <span className={styles.sectionTitle}>
                  <ShieldCheck size={14} aria-hidden="true" />
                  <span>{t('plugins.grants.declaredTitle')}</span>
                </span>
                <span className={styles.countTag}>{declaredRoots.length}</span>
              </header>
              <p className={styles.sectionHint}>{t('plugins.grants.declaredHint')}</p>
              {declaredRoots.length === 0 ? (
                <div className={styles.emptyRow}>{t('plugins.grants.declaredEmpty')}</div>
              ) : (
                <div className={styles.rowList}>
                  {declaredRoots.map((root) => {
                    const busy = busyKey === `approve:${root.id}`
                      || (root.grantId ? busyKey === `revoke:${root.grantId}` : false);
                    return (
                      <div key={root.id} className={styles.grantRow}>
                        <div className={styles.grantMain}>
                          <div className={styles.grantTitleLine}>
                            <span className={styles.grantTitle}>{rootLabel(root)}</span>
                            <span className={styles.tag}>
                              {kindLabel(root.kind, t)}
                            </span>
                            <span className={styles.tag}>
                              {modeLabel(root.mode, t)}
                            </span>
                            {root.approved ? (
                              <span className={styles.tagApproved}>
                                <Check size={10} aria-hidden="true" />
                                <span>{t('plugins.grants.approved')}</span>
                              </span>
                            ) : null}
                            {root.exists ? null : (
                              <span className={styles.tagMissing}>
                                {t('plugins.grants.missing')}
                              </span>
                            )}
                          </div>
                          <code className={styles.path} title={root.path}>
                            {root.path}
                          </code>
                          {root.reason ? (
                            <span className={styles.reason}>
                              {t('plugins.grants.reason', { reason: root.reason })}
                            </span>
                          ) : null}
                        </div>
                        <div className={styles.rowActions}>
                          {root.approved && root.grantId ? (
                            <button
                              type="button"
                              className={`${styles.actionButton} ${styles.actionButtonDanger}`}
                              disabled={busy}
                              onClick={() => void handleRevoke(root.grantId ?? '')}
                            >
                              <Trash2 size={13} aria-hidden="true" />
                              <span>{t('plugins.grants.revoke')}</span>
                            </button>
                          ) : (
                            <button
                              type="button"
                              className={styles.actionButton}
                              disabled={busy || !root.exists}
                              onClick={() => void handleApprove(root)}
                            >
                              <Check size={13} aria-hidden="true" />
                              <span>{t('plugins.grants.approve')}</span>
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>

            <section className={styles.sectionCard}>
              <header className={styles.sectionHeader}>
                <span className={styles.sectionTitle}>
                  <FolderLock size={14} aria-hidden="true" />
                  <span>{t('plugins.grants.grantedTitle')}</span>
                </span>
                <span className={styles.countTag}>{grants.length}</span>
              </header>
              <p className={styles.sectionHint}>{t('plugins.grants.grantedHint')}</p>
              {grants.length === 0 ? (
                <div className={styles.emptyRow}>{t('plugins.grants.grantedEmpty')}</div>
              ) : (
                <div className={styles.rowList}>
                  {grants.map((grant) => {
                    const busy = busyKey === `revoke:${grant.id}`;
                    return (
                      <div key={grant.id} className={styles.grantRow}>
                        <div className={styles.grantMain}>
                          <div className={styles.grantTitleLine}>
                            <span className={styles.grantTitle}>{grantLabel(grant)}</span>
                            <span className={styles.tag}>
                              {grant.source === 'declared'
                                ? t('plugins.grants.sourceDeclared')
                                : t('plugins.grants.sourcePicked')}
                            </span>
                            <span className={styles.tag}>
                              {kindLabel(grant.kind, t)}
                            </span>
                            <span className={styles.tag}>
                              {modeLabel(grant.mode, t)}
                            </span>
                          </div>
                          <code className={styles.path} title={grant.path}>
                            {grant.path}
                          </code>
                        </div>
                        <div className={styles.rowActions}>
                          <button
                            type="button"
                            className={`${styles.actionButton} ${styles.actionButtonDanger}`}
                            disabled={busy}
                            onClick={() => void handleRevoke(grant.id)}
                          >
                            {busy ? (
                              <RefreshCw
                                size={13}
                                className={styles.spin}
                                aria-hidden="true"
                              />
                            ) : (
                              <Trash2 size={13} aria-hidden="true" />
                            )}
                            <span>{t('plugins.grants.revoke')}</span>
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>
          </>
        )}
      </div>
    </Modal>
  );
};

export default ExtensionGrantsModal;
