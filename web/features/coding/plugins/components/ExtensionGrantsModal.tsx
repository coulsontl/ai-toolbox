import React from 'react';
import { App, AppSwitch, InlineNotice, Modal, Spin } from '@/ui';
import { Check, FolderLock, Globe, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  approvePluginDeclaredFsRoot,
  getPluginPagePolicy,
  listPluginDeclaredFsRoots,
  listPluginExtensionGrants,
  revokePluginExtensionGrant,
  savePluginPagePolicy,
  type DeclaredFsRootStatus,
  type ExtensionFsGrant,
  type InstalledPluginRecord,
  type PluginPagePolicyPatch,
  type PluginPagePolicyView,
} from '@/services';
import {
  formatPluginError,
  hasPluginFsAccess,
  hasPluginPagePolicy,
  pickLocalizedText,
} from '../utils/pluginFormatters';
import styles from './ExtensionGrantsModal.module.less';

interface ExtensionGrantsModalProps {
  open: boolean;
  plugin: InstalledPluginRecord | null;
  onClose: () => void;
  onChanged?: () => void;
}

type PagePolicySwitchKey = 'csp' | 'sameOrigin';

const kindLabel = (kind: string, t: (key: string) => string) =>
  kind === 'file' ? t('plugins.grants.kindFile') : t('plugins.grants.kindDir');

const modeLabel = (mode: string, t: (key: string) => string) =>
  mode === 'readwrite' ? t('plugins.grants.modeReadWrite') : t('plugins.grants.modeRead');

/**
 * Review the declared and user-picked filesystem grants of one extension and
 * the page sandbox / external-resource policy of its embedded pages.
 *
 * Declared roots are presets the package asks for; picked grants were chosen by
 * the reader through a system dialog. Both are stored by the Rust host and can
 * be revoked here. Page policy switches are persisted through the typed page
 * policy commands and take effect after the page reloads.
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
  const [pagePolicy, setPagePolicy] = React.useState<PluginPagePolicyView | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [busyKey, setBusyKey] = React.useState<string | null>(null);
  const [policyBusy, setPolicyBusy] = React.useState<PagePolicySwitchKey | null>(null);
  const requestSeqRef = React.useRef(0);

  const showFsSection = plugin ? hasPluginFsAccess(plugin) : false;
  const showPagePolicy = plugin ? hasPluginPagePolicy(plugin) : false;

  const load = React.useCallback(async (silent = false) => {
    if (!plugin) {
      return;
    }
    const requestId = requestSeqRef.current + 1;
    requestSeqRef.current = requestId;
    if (!silent) {
      setLoading(true);
    }
    const [rootsResult, grantsResult, policyResult] = await Promise.allSettled([
      showFsSection
        ? listPluginDeclaredFsRoots(plugin.id)
        : Promise.resolve<DeclaredFsRootStatus[]>([]),
      showFsSection
        ? listPluginExtensionGrants(plugin.id)
        : Promise.resolve<ExtensionFsGrant[]>([]),
      showPagePolicy
        ? getPluginPagePolicy(plugin.id)
        : Promise.resolve<PluginPagePolicyView | null>(null),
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
    if (policyResult.status === 'fulfilled') {
      setPagePolicy(policyResult.value);
    }
    const failure = [rootsResult, grantsResult, policyResult].find(
      (result): result is PromiseRejectedResult => result.status === 'rejected',
    );
    setError(failure ? formatPluginError(failure.reason) : null);
    setLoading(false);
  }, [plugin, showFsSection, showPagePolicy]);

  React.useEffect(() => {
    if (!open || !plugin) {
      return;
    }
    setDeclaredRoots([]);
    setGrants([]);
    setPagePolicy(null);
    setError(null);
    setBusyKey(null);
    setPolicyBusy(null);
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

  const handleSavePagePolicy = async (
    patch: PluginPagePolicyPatch,
    key: PagePolicySwitchKey,
  ) => {
    if (!plugin) {
      return;
    }
    setPolicyBusy(key);
    try {
      const next = await savePluginPagePolicy(plugin.id, patch);
      setPagePolicy(next);
      message.success(t('plugins.grants.pagePolicySaved'));
      onChanged?.();
    } catch (saveError) {
      message.error(
        t('plugins.grants.pagePolicySaveFailed', {
          error: formatPluginError(saveError),
        }),
      );
    } finally {
      setPolicyBusy(null);
    }
  };

  const rootLabel = (root: DeclaredFsRootStatus) =>
    pickLocalizedText(root.labels, root.label || root.id, i18n.language);

  const grantLabel = (grant: ExtensionFsGrant) => grant.label || grant.path;

  const pluginName = plugin?.displayName || plugin?.packageName || '';
  const modalTitle = showFsSection && showPagePolicy
    ? t('plugins.grants.fullTitle', { name: pluginName })
    : showPagePolicy
      ? t('plugins.grants.pageTitle', { name: pluginName })
      : t('plugins.grants.title', { name: pluginName });
  const introText = showFsSection && showPagePolicy
    ? t('plugins.grants.fullIntro')
    : showPagePolicy
      ? t('plugins.grants.pageIntro')
      : t('plugins.grants.intro');
  const cspRows = pagePolicy
    ? [
        {
          key: 'script-src',
          label: t('plugins.grants.cspScriptSrc'),
          sources: pagePolicy.pageCsp?.scriptSrc ?? [],
        },
        {
          key: 'connect-src',
          label: t('plugins.grants.cspConnectSrc'),
          sources: pagePolicy.pageCsp?.connectSrc ?? [],
        },
        {
          key: 'img-src',
          label: t('plugins.grants.cspImgSrc'),
          sources: pagePolicy.pageCsp?.imgSrc ?? [],
        },
        {
          key: 'frame-src',
          label: t('plugins.grants.cspFrameSrc'),
          sources: pagePolicy.pageCsp?.frameSrc ?? [],
        },
      ].filter((row) => row.sources.length > 0)
    : [];

  return (
    <Modal
      open={open}
      title={modalTitle}
      width={700}
      footer={null}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <InlineNotice type="info" title={introText} />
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
            {showFsSection ? (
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
            ) : null}

            {showPagePolicy && pagePolicy ? (
              <section className={styles.sectionCard}>
                <header className={styles.sectionHeader}>
                  <span className={styles.sectionTitle}>
                    <Globe size={14} aria-hidden="true" />
                    <span>{t('plugins.grants.pagePolicyTitle')}</span>
                  </span>
                </header>
                <p className={styles.sectionHint}>{t('plugins.grants.pagePolicyHint')}</p>

                <div className={styles.policyBlock}>
                  <span className={styles.policyBlockTitle}>
                    {t('plugins.grants.pageCspTitle')}
                  </span>
                  {cspRows.length === 0 ? (
                    <div className={styles.emptyRow}>{t('plugins.grants.pageCspEmpty')}</div>
                  ) : (
                    <div className={styles.cspList}>
                      {cspRows.map((row) => (
                        <div key={row.key} className={styles.cspRow}>
                          <span className={styles.cspDirective}>{row.label}</span>
                          <div className={styles.cspSources}>
                            {row.sources.map((source) => (
                              <code key={source} className={styles.cspSource}>
                                {source}
                              </code>
                            ))}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>

                <div className={styles.policyRow}>
                  <div className={styles.policyRowMain}>
                    <span className={styles.policyRowTitle}>
                      {t('plugins.grants.allowExternalCsp')}
                    </span>
                    <span className={styles.policyRowHint}>
                      {pagePolicy.hasDeclaredPageCsp
                        ? t('plugins.grants.allowExternalCspHint')
                        : t('plugins.grants.allowExternalCspDisabledHint')}
                    </span>
                  </div>
                  <div className={styles.policyRowControl}>
                    <AppSwitch
                      size="sm"
                      checked={pagePolicy.allowExternalCsp}
                      disabled={!pagePolicy.hasDeclaredPageCsp || policyBusy !== null}
                      loading={policyBusy === 'csp'}
                      ariaLabel={t('plugins.grants.allowExternalCsp')}
                      onChange={(checked) => void handleSavePagePolicy(
                        { allowExternalCsp: checked },
                        'csp',
                      )}
                    />
                  </div>
                </div>

                <div className={styles.policyRow}>
                  <div className={styles.policyRowMain}>
                    <span className={styles.policyRowTitle}>
                      {t('plugins.grants.allowSameOrigin')}
                    </span>
                    <span className={styles.policyRowHint}>
                      {t('plugins.grants.allowSameOriginHint')}
                    </span>
                  </div>
                  <div className={styles.policyRowControl}>
                    <AppSwitch
                      size="sm"
                      checked={pagePolicy.allowSameOrigin}
                      disabled={!pagePolicy.isolatedOrigin || policyBusy !== null}
                      loading={policyBusy === 'sameOrigin'}
                      ariaLabel={t('plugins.grants.allowSameOrigin')}
                      onChange={(checked) => void handleSavePagePolicy(
                        { allowSameOrigin: checked },
                        'sameOrigin',
                      )}
                    />
                  </div>
                </div>

                {pagePolicy.isolatedOrigin ? null : (
                  <InlineNotice
                    type="info"
                    title={t('plugins.grants.allowSameOriginDisabledHint')}
                    description={pagePolicy.isolatedOriginReason || undefined}
                  />
                )}
              </section>
            ) : null}
          </>
        )}
      </div>
    </Modal>
  );
};

export default ExtensionGrantsModal;
