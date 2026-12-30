import React from 'react';
import { App, Checkbox, Modal, Tooltip } from '@/ui';
import { ArrowRight, Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  setPluginProviderTransformOptions,
  updateCustomChannel,
  type CustomChannelTransformOptions,
  type CustomChannelView,
} from '@/services';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  DEFAULT_CUSTOM_TRANSFORM_OPTIONS,
  normalizeReasoningEffortMapping,
  REASONING_EFFORT_VALUES,
  validateReasoningEffortMapping,
  type ReasoningEffortMappingIssue,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

/** Generic transform-editing target shared by custom channels and plugin channels. */
export interface CustomChannelTransformTarget {
  id: string;
  name: string;
  kind: 'custom' | 'plugin';
  transformOptions?: CustomChannelTransformOptions;
}

export type CustomChannelTransformSaveResult =
  | { kind: 'custom'; channel: CustomChannelView }
  | {
    kind: 'plugin';
    providerId: string;
    transformOptions: CustomChannelTransformOptions;
  };

interface CustomChannelTransformModalProps {
  open: boolean;
  target: CustomChannelTransformTarget | null;
  onClose: () => void;
  onSaved: (result: CustomChannelTransformSaveResult) => void;
}

interface ReasoningMappingDraft {
  from: string;
  to: string;
}

const REASONING_EFFORT_OPTIONS = REASONING_EFFORT_VALUES.map((value) => ({ value }));

/** Protocol-normalization switches and reasoning-effort translation rules. */
const CustomChannelTransformModal: React.FC<CustomChannelTransformModalProps> = ({
  open,
  target,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  const [forceArrayInstructions, setForceArrayInstructions] = React.useState(false);
  const [forceArrayInputs, setForceArrayInputs] = React.useState(false);
  const [forceArrayStop, setForceArrayStop] = React.useState(false);
  const [replaceDeveloperRoleWithSystem, setReplaceDeveloperRoleWithSystem] = React.useState(false);
  const [mappings, setMappings] = React.useState<ReasoningMappingDraft[]>([]);
  const [newFrom, setNewFrom] = React.useState('');
  const [newTo, setNewTo] = React.useState('');
  const [mappingError, setMappingError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!target) {
      return;
    }
    const targetKey = `${target.kind}:${target.id}`;
    if (lastInitRef.current === targetKey) {
      return;
    }
    lastInitRef.current = targetKey;
    const options = target.transformOptions ?? DEFAULT_CUSTOM_TRANSFORM_OPTIONS;
    setForceArrayInstructions(Boolean(options.forceArrayInstructions));
    setForceArrayInputs(Boolean(options.forceArrayInputs));
    setForceArrayStop(Boolean(options.forceArrayStop));
    setReplaceDeveloperRoleWithSystem(Boolean(options.replaceDeveloperRoleWithSystem));
    setMappings((options.reasoningEffortMapping ?? []).map((rule) => ({ ...rule })));
    setNewFrom('');
    setNewTo('');
    setMappingError(null);
    setSaving(false);
    setFormError(null);
  }, [target, open]);

  const mappingIssueLabel = (issue: ReasoningEffortMappingIssue): string => {
    switch (issue) {
      case 'fromRequired':
        return t('plugins.accounts.custom.transformModal.fromRequired');
      case 'toRequired':
        return t('plugins.accounts.custom.transformModal.toRequired');
      case 'duplicateFrom':
        return t('plugins.accounts.custom.transformModal.duplicateFrom', {
          from: newFrom.trim(),
        });
      default:
        return '';
    }
  };

  const handleAddMapping = () => {
    const issue = validateReasoningEffortMapping(mappings, newFrom, newTo);
    if (issue) {
      setMappingError(mappingIssueLabel(issue));
      return;
    }
    setMappings((current) => [
      ...current,
      { from: newFrom.trim(), to: newTo.trim() },
    ]);
    setNewFrom('');
    setNewTo('');
    setMappingError(null);
  };

  const handleSave = async () => {
    if (!target) {
      return;
    }
    const transformOptions: CustomChannelTransformOptions = {
      forceArrayInstructions,
      forceArrayInputs,
      forceArrayStop,
      replaceDeveloperRoleWithSystem,
      reasoningEffortMapping: normalizeReasoningEffortMapping(mappings),
    };
    setSaving(true);
    setFormError(null);
    try {
      if (target.kind === 'plugin') {
        const saved = await setPluginProviderTransformOptions(
          target.id,
          transformOptions,
        );
        onSaved({
          kind: 'plugin',
          providerId: target.id,
          transformOptions: saved,
        });
      } else {
        const saved = await updateCustomChannel({
          id: target.id,
          transformOptions,
        });
        onSaved({ kind: 'custom', channel: saved });
      }
      message.success(t('plugins.accounts.custom.transformModal.saved'));
      onClose();
    } catch (error) {
      setFormError(t('plugins.accounts.custom.transformModal.saveFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open && Boolean(target)}
      title={target
        ? t('plugins.accounts.custom.transformModal.title', { name: target.name })
        : ''}
      width="min(820px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        {target?.kind === 'plugin' ? (
          <InlineNotice
            type="info"
            title={t('plugins.accounts.custom.transformModal.pluginNotice')}
          />
        ) : null}

        <div className={styles.sectionCard}>
          <h3 className={styles.modalSectionTitle}>
            {t('plugins.accounts.custom.transformModal.sectionNormalize')}
          </h3>
          <div className={styles.checkboxList}>
            <label className={styles.checkboxRow}>
              <Checkbox
                checked={forceArrayInstructions}
                onChange={(event) => setForceArrayInstructions(event.target.checked)}
              />
              <span className={styles.checkboxText}>
                <span className={styles.checkboxLabel}>
                  {t('plugins.accounts.custom.transformModal.forceArrayInstructions')}
                </span>
                <span className={styles.checkboxDesc}>
                  {t('plugins.accounts.custom.transformModal.forceArrayInstructionsHint')}
                </span>
              </span>
            </label>
            <label className={styles.checkboxRow}>
              <Checkbox
                checked={forceArrayInputs}
                onChange={(event) => setForceArrayInputs(event.target.checked)}
              />
              <span className={styles.checkboxText}>
                <span className={styles.checkboxLabel}>
                  {t('plugins.accounts.custom.transformModal.forceArrayInputs')}
                </span>
                <span className={styles.checkboxDesc}>
                  {t('plugins.accounts.custom.transformModal.forceArrayInputsHint')}
                </span>
              </span>
            </label>
            <label className={styles.checkboxRow}>
              <Checkbox
                checked={forceArrayStop}
                onChange={(event) => setForceArrayStop(event.target.checked)}
              />
              <span className={styles.checkboxText}>
                <span className={styles.checkboxLabel}>
                  {t('plugins.accounts.custom.transformModal.forceArrayStop')}
                </span>
                <span className={styles.checkboxDesc}>
                  {t('plugins.accounts.custom.transformModal.forceArrayStopHint')}
                </span>
              </span>
            </label>
            <label className={styles.checkboxRow}>
              <Checkbox
                checked={replaceDeveloperRoleWithSystem}
                onChange={(event) => setReplaceDeveloperRoleWithSystem(event.target.checked)}
              />
              <span className={styles.checkboxText}>
                <span className={styles.checkboxLabel}>
                  {t('plugins.accounts.custom.transformModal.replaceDeveloperRoleWithSystem')}
                </span>
                <span className={styles.checkboxDesc}>
                  {t('plugins.accounts.custom.transformModal.replaceDeveloperRoleWithSystemHint')}
                </span>
              </span>
            </label>
          </div>
        </div>

        <div className={styles.sectionCard}>
          <h3 className={styles.modalSectionTitle}>
            {t('plugins.accounts.custom.transformModal.sectionReasoning')}
          </h3>
          <span className={styles.sectionHint}>
            {t('plugins.accounts.custom.transformModal.reasoningHint')}
          </span>

          {mappings.length === 0 ? (
            <div className={styles.inlineEmpty}>
              {t('plugins.accounts.custom.transformModal.mappingEmpty')}
            </div>
          ) : (
            <div className={styles.mappingList}>
              {mappings.map((rule, index) => (
                <div key={`${rule.from}-${index}`} className={styles.mappingRow}>
                  <code className={styles.mappingValue}>{rule.from}</code>
                  <ArrowRight size={14} className={styles.mappingArrow} aria-hidden="true" />
                  <code className={styles.mappingValue}>{rule.to}</code>
                  <Tooltip title={t('plugins.accounts.custom.transformModal.remove')}>
                    <button
                      type="button"
                      className={`${styles.rowIconButton} ${styles.mappingRowDelete}`}
                      aria-label={t('plugins.accounts.custom.transformModal.remove', {
                        from: rule.from,
                      })}
                      onClick={() => setMappings((current) => current.filter(
                        (_, rowIndex) => rowIndex !== index,
                      ))}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                    </button>
                  </Tooltip>
                </div>
              ))}
            </div>
          )}

          <div className={styles.mappingAddRow}>
            <ImeSafeAutoComplete
              value={newFrom}
              options={REASONING_EFFORT_OPTIONS}
              onChange={(value) => setNewFrom(value)}
              placeholder={t('plugins.accounts.custom.transformModal.fromPlaceholder')}
              aria-label={t('plugins.accounts.custom.transformModal.from')}
              className={styles.mappingInput}
            />
            <ArrowRight size={14} className={styles.mappingArrow} aria-hidden="true" />
            <ImeSafeAutoComplete
              value={newTo}
              options={REASONING_EFFORT_OPTIONS}
              onChange={(value) => setNewTo(value)}
              placeholder={t('plugins.accounts.custom.transformModal.toPlaceholder')}
              aria-label={t('plugins.accounts.custom.transformModal.to')}
              className={styles.mappingInput}
            />
            <button
              type="button"
              className={styles.smallButton}
              onClick={handleAddMapping}
            >
              <Plus size={13} aria-hidden="true" />
              <span>{t('plugins.accounts.custom.transformModal.add')}</span>
            </button>
          </div>

          {mappingError ? (
            <div className={styles.inlineError}>{mappingError}</div>
          ) : null}
        </div>

        {formError ? <div className={styles.formError}>{formError}</div> : null}

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={saving}
            onClick={onClose}
          >
            {t('common.cancel')}
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={saving || !target}
            onClick={() => void handleSave()}
          >
            <span>
              {saving
                ? t('plugins.accounts.custom.transformModal.saving')
                : t('plugins.accounts.custom.transformModal.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelTransformModal;
