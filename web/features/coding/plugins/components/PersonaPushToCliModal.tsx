import React from 'react';
import { App, Checkbox, Modal, Spin } from 'antd';
import { Check, Send, TriangleAlert } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  listPersonaPromptTargets,
  pushPersonaToClis,
  type PersonaPromptTarget,
  type PersonaPushCliResult,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import { personaPromptLayerLabel } from '../utils/personaHelpers';
import styles from './PersonaModals.module.less';

interface PersonaPushToCliModalProps {
  open: boolean;
  personaId: string | null;
  personaName: string;
  /** Body length used to warn about a target's hard character limit. */
  personaBodyLength?: number;
  onClose: () => void;
}

const PersonaPushToCliModal: React.FC<PersonaPushToCliModalProps> = ({
  open,
  personaId,
  personaName,
  personaBodyLength = 0,
  onClose,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [targets, setTargets] = React.useState<PersonaPromptTarget[]>([]);
  const [selected, setSelected] = React.useState<Set<string>>(() => new Set());
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [pushing, setPushing] = React.useState(false);
  const [pushError, setPushError] = React.useState<string | null>(null);
  const [results, setResults] = React.useState<PersonaPushCliResult[] | null>(null);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    let disposed = false;
    setLoading(true);
    setLoadError(null);
    setPushError(null);
    setResults(null);
    setPushing(false);
    listPersonaPromptTargets()
      .then((next) => {
        if (disposed) {
          return;
        }
        setTargets(next);
        setSelected(new Set());
      })
      .catch((error) => {
        if (!disposed) {
          setLoadError(formatPluginError(error));
        }
      })
      .finally(() => {
        if (!disposed) {
          setLoading(false);
        }
      });
    return () => {
      disposed = true;
    };
  }, [open]);

  const toggleTarget = (key: string, checked: boolean) => {
    setSelected((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(key);
      } else {
        next.delete(key);
      }
      return next;
    });
  };

  const handlePush = async () => {
    if (!personaId || selected.size === 0 || pushing) {
      return;
    }
    setPushing(true);
    setPushError(null);
    try {
      const next = await pushPersonaToClis(personaId, Array.from(selected));
      setResults(next);
      const failed = next.filter((item) => !item.success).length;
      if (failed > 0) {
        message.warning(t('plugins.personas.push.partial', { failed }));
      } else {
        message.success(t('plugins.personas.push.successAll', { count: next.length }));
      }
    } catch (error) {
      setPushError(
        t('plugins.personas.push.pushFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setPushing(false);
    }
  };

  const builtinTargets = targets.filter((target) => target.kind === 'builtin');
  const agentTargets = targets.filter((target) => target.kind !== 'builtin');

  const renderTargetGroup = (title: string, group: PersonaPromptTarget[]) => {
    if (group.length === 0) {
      return null;
    }
    return (
      <div className={styles.targetGroup}>
        <div className={styles.groupHeader}>
          <span className={styles.groupTitle}>{title}</span>
          <span className={styles.groupCount}>{group.length}</span>
        </div>
        <div className={styles.targetGrid}>
          {group.map((target) => {
            const layerLabel = personaPromptLayerLabel(target.layer, t);
            const maxChars = target.maxChars ?? null;
            const limitExceeded = typeof maxChars === 'number'
              && maxChars > 0
              && personaBodyLength > maxChars;
            return (
              <label key={target.key} className={styles.targetOption}>
                <Checkbox
                  checked={selected.has(target.key)}
                  onChange={(event) => toggleTarget(target.key, event.target.checked)}
                />
                <span className={styles.targetBody}>
                  <span className={styles.targetTopRow}>
                    <span className={styles.targetName}>{target.displayName}</span>
                    {layerLabel ? (
                      <span className={styles.targetLayer}>{layerLabel}</span>
                    ) : null}
                  </span>
                  {target.targetFile ? (
                    <code className={styles.targetFile} title={target.targetFile}>
                      {target.targetFile}
                    </code>
                  ) : (
                    <code className={styles.targetKey}>{target.key}</code>
                  )}
                  {target.note ? (
                    <span className={styles.targetNote}>{target.note}</span>
                  ) : null}
                  {limitExceeded ? (
                    <span className={styles.targetWarning}>
                      <TriangleAlert size={11} aria-hidden="true" />
                      <span>
                        {t('plugins.personas.push.limitExceeded', {
                          name: target.displayName,
                          limit: maxChars.toLocaleString('en-US'),
                          chars: personaBodyLength.toLocaleString('en-US'),
                        })}
                      </span>
                    </span>
                  ) : null}
                </span>
              </label>
            );
          })}
        </div>
      </div>
    );
  };

  return (
    <Modal
      open={open}
      title={t('plugins.personas.push.title')}
      width={640}
      footer={null}
      onCancel={pushing ? undefined : onClose}
      mask={{ closable: !pushing }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <p className={styles.introText}>
          {t('plugins.personas.push.intro', { name: personaName || personaId || '' })}
        </p>

        <div className={styles.noticeWarning}>
          <TriangleAlert size={14} aria-hidden="true" />
          <span>{t('plugins.personas.push.overwriteNotice')}</span>
        </div>

        {loading ? (
          <div className={styles.loadingRow}>
            <Spin size="small" />
            <span>{t('common.loading')}</span>
          </div>
        ) : null}

        {loadError ? (
          <div className={styles.inlineError}>
            {t('plugins.personas.push.targetsLoadFailed', { error: loadError })}
          </div>
        ) : null}

        {!loading && !loadError && targets.length === 0 ? (
          <span className={styles.emptyText}>{t('plugins.personas.push.noTargets')}</span>
        ) : null}

        {targets.length > 0 ? (
          <>
            <div className={styles.selectionActions}>
              <button
                type="button"
                className={styles.textButton}
                onClick={() => setSelected(new Set(targets.map((target) => target.key)))}
              >
                <Check size={13} aria-hidden="true" />
                <span>{t('plugins.personas.push.selectAll')}</span>
              </button>
              <button
                type="button"
                className={styles.textButton}
                onClick={() => setSelected(new Set())}
              >
                {t('plugins.personas.push.clearAll')}
              </button>
              <span className={styles.selectionCount}>
                {t('plugins.personas.push.pushSelected', { count: selected.size })}
              </span>
            </div>
            <div className={styles.targetList}>
              {renderTargetGroup(t('plugins.personas.push.builtinGroup'), builtinTargets)}
              {renderTargetGroup(t('plugins.personas.push.agentGroup'), agentTargets)}
            </div>
          </>
        ) : null}

        {pushError ? <div className={styles.formError}>{pushError}</div> : null}

        {results ? (
          <div className={styles.importResult}>
            <span className={styles.sectionTitle}>
              {t('plugins.personas.push.resultTitle')}
            </span>
            {results.map((result) => (
              <div key={result.cliKey} className={styles.resultRow}>
                <span className={
                  !result.success
                    ? styles.resultFailed
                    : result.action === 'created'
                      ? styles.resultCreated
                      : styles.resultUpdated
                }>
                  {result.success
                    ? result.action === 'created'
                      ? t('plugins.personas.push.created')
                      : t('plugins.personas.push.updated')
                    : t('plugins.personas.push.failed')}
                </span>
                <span className={styles.resultName}>{result.displayName}</span>
                <span className={result.success ? styles.resultMeta : styles.resultError}>
                  {result.success ? '' : result.message}
                </span>
              </div>
            ))}
          </div>
        ) : null}

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={pushing}
            onClick={onClose}
          >
            {t('plugins.personas.push.close')}
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={pushing || !personaId || selected.size === 0}
            onClick={() => void handlePush()}
          >
            <Send size={15} aria-hidden="true" />
            <span>
              {pushing
                ? t('plugins.personas.push.pushing')
                : t('plugins.personas.push.push')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default PersonaPushToCliModal;
