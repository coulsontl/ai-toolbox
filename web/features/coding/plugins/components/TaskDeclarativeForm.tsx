import React from 'react';
import {
  Button,
  Input,
  InputNumber,
  Popconfirm,
  Select,
  Switch,
} from '@/ui';
import {
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  Loader2,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import type {
  PluginTaskActionDef,
  PluginTaskFieldDef,
  PluginTaskOutcome,
  PluginTaskStatusFieldDef,
} from '@/services';
import { encodeQrSvgDataUrl } from '../utils/taskQrSvg';
import {
  MASKED_SECRET_DISPLAY,
  isFieldVisible,
  isTaskSecretField,
  resolveMaskedSecretInput,
  resolveTaskSecretFieldState,
  type TaskSecretFieldState,
} from '../utils/taskHelpers';
import styles from './TaskDeclarativeForm.module.less';

export interface TaskActionFeedback {
  outcome: PluginTaskOutcome;
  error?: string | null;
}

export interface TaskDeclarativeFormProps {
  fields: PluginTaskFieldDef[];
  values: Record<string, unknown>;
  onValueChange: (key: string, value: unknown) => void;
  savedSecrets?: Record<string, boolean>;
  secretValues?: Record<string, string>;
  clearSecrets?: string[];
  onSecretChange: (key: string, value: string) => void;
  onClearSecretChange: (key: string, clear: boolean) => void;
  /** Preview mode: reuse saved secrets read-only without offering a clear action. */
  savedSecretsLocked?: boolean;
  /** Decrypted plaintext of saved secrets, fetched on demand via `onRevealSecret`. */
  revealedSecrets?: Record<string, string>;
  /** Keys whose plaintext is currently being fetched from the backend. */
  revealingSecretKeys?: Record<string, boolean>;
  /** Fetch one saved secret's plaintext; resolves to the plaintext or `null`. */
  onRevealSecret?: (key: string) => Promise<string | null> | void;
  /** Change this token when the owning task/session resets to hide shown secrets. */
  resetKey?: string | number;
  actions?: PluginTaskActionDef[];
  onAction?: (action: PluginTaskActionDef) => void | Promise<void>;
  actionBusyId?: string | null;
  statusFields?: PluginTaskStatusFieldDef[];
  statusSummary?: Record<string, string>;
  feedback?: TaskActionFeedback | null;
  disabled?: boolean;
  className?: string;
}

interface TaskSecretStateInfo {
  saved: boolean;
  cleared: boolean;
  draft: string;
  state: TaskSecretFieldState;
}

const TaskDeclarativeForm: React.FC<TaskDeclarativeFormProps> = ({
  fields,
  values,
  onValueChange,
  savedSecrets = {},
  secretValues = {},
  clearSecrets = [],
  onSecretChange,
  onClearSecretChange,
  savedSecretsLocked = false,
  revealedSecrets = {},
  revealingSecretKeys = {},
  onRevealSecret,
  resetKey,
  actions = [],
  onAction,
  actionBusyId = null,
  statusFields = [],
  statusSummary = {},
  feedback = null,
  disabled = false,
  className,
}) => {
  const { t } = useTranslation();
  const [advancedOpen, setAdvancedOpen] = React.useState(false);
  const [cooldowns, setCooldowns] = React.useState<Record<string, number>>({});
  const [now, setNow] = React.useState(() => Date.now());
  const [visibleSecrets, setVisibleSecrets] = React.useState<Record<string, boolean>>({});
  const revealedSecretsRef = React.useRef(revealedSecrets);
  revealedSecretsRef.current = revealedSecrets;
  // Per-key operation version so an async reveal that resolves after the user
  // edited, cleared, toggled again or switched task is discarded.
  const secretOpSeqRef = React.useRef<Record<string, number>>({});
  const bumpSecretOpSeq = (key: string): number => {
    const next = (secretOpSeqRef.current[key] ?? 0) + 1;
    secretOpSeqRef.current[key] = next;
    return next;
  };
  const hasActiveCooldown = Object.values(cooldowns).some((until) => until > now);

  React.useEffect(() => {
    if (!hasActiveCooldown) return undefined;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [hasActiveCooldown]);

  // Hide every revealed secret again when the owning task/script changes or the
  // drawer reopens, so plaintext does not linger across form sessions.
  const secretResetSignature = React.useMemo(() => [
    String(resetKey ?? ''),
    fields.map((field) => field.key).join(','),
    Object.keys(savedSecrets).sort().join(','),
  ].join('|'), [fields, resetKey, savedSecrets]);

  React.useEffect(() => {
    secretOpSeqRef.current = {};
    setVisibleSecrets((current) => (Object.keys(current).length === 0 ? current : {}));
  }, [secretResetSignature]);

  const basicFields = fields.filter((field) => field.group !== 'advanced' && isFieldVisible(field, values));
  const advancedFields = fields.filter((field) => field.group === 'advanced' && isFieldVisible(field, values));
  const footerActions = actions.filter((action) => action.placement !== 'inline');

  const runAction = (action: PluginTaskActionDef) => {
    if (disabled || actionBusyId || !onAction) return;
    const cooldownSeconds = action.cooldownSeconds ?? 0;
    if (cooldownSeconds > 0) {
      setCooldowns((current) => ({
        ...current,
        [action.id]: Date.now() + cooldownSeconds * 1000,
      }));
    }
    void Promise.resolve(onAction(action)).catch(() => {
      // The owner renders the failure; this only prevents an unhandled
      // rejection when a future caller forgets to catch.
    });
  };

  const renderActionButton = (action: PluginTaskActionDef) => {
    const remaining = Math.max(0, Math.ceil(((cooldowns[action.id] ?? 0) - now) / 1000));
    const busy = actionBusyId === action.id;
    const blocked = disabled || busy || remaining > 0 || !onAction;
    const label = remaining > 0
      ? t('plugins.tasks.form.cooldown', { seconds: remaining })
      : action.label;
    const variant = action.variant ?? 'outline';
    const button = (
      <Button
        key={action.id}
        type={variant === 'default' ? 'primary' : 'default'}
        danger={variant === 'destructive'}
        loading={busy}
        disabled={blocked}
        autoInsertSpace={false}
        onClick={action.confirm ? undefined : () => runAction(action)}
      >
        {label}
      </Button>
    );
    if (!action.confirm) return button;
    return (
      <Popconfirm
        key={action.id}
        title={action.confirm}
        okText={t('plugins.tasks.form.confirmOk')}
        cancelText={t('plugins.tasks.form.confirmCancel')}
        disabled={blocked}
        onConfirm={() => runAction(action)}
      >
        {button}
      </Popconfirm>
    );
  };

  const secretStateFor = (field: PluginTaskFieldDef): TaskSecretStateInfo => {
    const saved = Boolean(savedSecrets[field.key]);
    const cleared = clearSecrets.includes(field.key);
    const touched = Object.prototype.hasOwnProperty.call(secretValues, field.key);
    const draft = secretValues[field.key] ?? '';
    return {
      saved,
      cleared,
      draft,
      state: resolveTaskSecretFieldState({ saved, cleared, touched, draft }),
    };
  };

  const renderSecretAction = (field: PluginTaskFieldDef) => {
    if (savedSecretsLocked) return null;
    const saved = Boolean(savedSecrets[field.key]);
    const cleared = clearSecrets.includes(field.key);
    if (!saved && !cleared) return null;
    return (
      <button
        type="button"
        className={styles.secretButton}
        onClick={() => {
          bumpSecretOpSeq(field.key);
          onClearSecretChange(field.key, !cleared);
          setVisibleSecrets((current) => {
            if (!current[field.key]) return current;
            const next = { ...current };
            delete next[field.key];
            return next;
          });
        }}
      >
        {cleared
          ? t('plugins.tasks.form.undoClearSecret')
          : t('plugins.tasks.form.clearSecret')}
      </button>
    );
  };

  const renderSecretHint = (field: PluginTaskFieldDef) => {
    const saved = Boolean(savedSecrets[field.key]);
    const cleared = clearSecrets.includes(field.key);
    if (!saved && !cleared) return null;
    if (savedSecretsLocked) {
      return (
        <div className={styles.secretRow}>
          <span className={styles.secretLockedHint}>
            {t('plugins.tasks.form.secretPreviewReuseHint')}
          </span>
        </div>
      );
    }
    if (!cleared) return null;
    return (
      <div className={styles.secretRow}>
        <span className={styles.secretClearedHint}>
          {t('plugins.tasks.form.secretClearedHint')}
        </span>
      </div>
    );
  };

  const secretPlaceholder = (field: PluginTaskFieldDef) => {
    if (clearSecrets.includes(field.key)) return t('plugins.tasks.form.secretClearedPlaceholder');
    if (savedSecrets[field.key]) {
      return savedSecretsLocked
        ? t('plugins.tasks.form.secretReusePlaceholder')
        : t('plugins.tasks.form.secretSavedPlaceholder');
    }
    return field.placeholder || '';
  };

  const selectSecretMaskOnFocus = (
    event: React.FocusEvent<HTMLInputElement | HTMLTextAreaElement>,
  ) => {
    event.currentTarget.select();
  };

  const handleToggleSecretVisibility = async (
    field: PluginTaskFieldDef,
    pristineSaved: boolean,
  ) => {
    const key = field.key;
    if (savedSecretsLocked && savedSecrets[key]) return;
    if (revealingSecretKeys[key]) return;
    const revealedKnown = revealedSecretsRef.current[key] !== undefined;
    const currentlyVisible = Boolean(visibleSecrets[key]) && (!pristineSaved || revealedKnown);
    if (currentlyVisible) {
      bumpSecretOpSeq(key);
      setVisibleSecrets((current) => ({ ...current, [key]: false }));
      return;
    }
    if (!pristineSaved || revealedKnown) {
      bumpSecretOpSeq(key);
      setVisibleSecrets((current) => ({ ...current, [key]: true }));
      return;
    }
    if (!onRevealSecret) return;
    const opSeq = bumpSecretOpSeq(key);
    const result = await onRevealSecret(key);
    if (secretOpSeqRef.current[key] !== opSeq) return;
    const revealed = typeof result === 'string'
      ? result
      : revealedSecretsRef.current[key];
    if (revealed === undefined) return;
    setVisibleSecrets((current) => ({ ...current, [key]: true }));
  };

  const renderSecretToggle = (field: PluginTaskFieldDef) => {
    const key = field.key;
    const { saved, state } = secretStateFor(field);
    if (savedSecretsLocked && saved) return null;
    const pristineSaved = state === 'saved';
    const revealed = revealedSecrets[key];
    const revealing = Boolean(revealingSecretKeys[key]);
    const visible = Boolean(visibleSecrets[key])
      && (!pristineSaved || revealed !== undefined);
    const label = revealing
      ? t('plugins.tasks.form.revealingSecret')
      : visible
        ? t('plugins.tasks.form.hideSecret')
        : t('plugins.tasks.form.showSecret');
    return (
      <button
        type="button"
        className={styles.secretIconButton}
        aria-label={label}
        title={label}
        disabled={disabled || revealing}
        onClick={() => void handleToggleSecretVisibility(field, pristineSaved)}
      >
        {revealing ? (
          <Loader2 size={14} className={styles.secretSpin} aria-hidden="true" />
        ) : visible ? (
          <EyeOff size={14} aria-hidden="true" />
        ) : (
          <Eye size={14} aria-hidden="true" />
        )}
      </button>
    );
  };

  const renderSecretControl = (field: PluginTaskFieldDef) => {
    const key = field.key;
    const controlDisabled = disabled;
    const multiline = field.type === 'textarea';
    const {
      saved,
      cleared,
      draft,
      state,
    } = secretStateFor(field);
    const locked = savedSecretsLocked && saved;
    const pristineSaved = state === 'saved';
    const revealed = revealedSecrets[key];
    const visible = Boolean(visibleSecrets[key])
      && (!pristineSaved || revealed !== undefined);
    // Any edit invalidates a pending reveal so it cannot flip the new draft to plaintext.
    const emitSecretChange = (value: string) => {
      bumpSecretOpSeq(key);
      onSecretChange(key, value);
    };
    // Saved secrets show the display mask by default; hidden non-empty
    // multiline drafts keep the mask too so newlines are never flattened.
    const showMask = (saved && !cleared && locked)
      || (!locked && !visible && (pristineSaved || (multiline && draft !== '')));

    if (showMask) {
      const handleMaskedChange = (
        event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>,
      ) => {
        if (locked) return;
        const nextValue = resolveMaskedSecretInput(event.target.value);
        if (multiline) {
          setVisibleSecrets((current) => ({ ...current, [key]: true }));
        }
        emitSecretChange(nextValue);
      };
      if (multiline) {
        return (
          <Input.TextArea
            value={MASKED_SECRET_DISPLAY}
            disabled={controlDisabled}
            readOnly={locked}
            autoSize={{ minRows: 2, maxRows: 6 }}
            onFocus={selectSecretMaskOnFocus}
            onChange={handleMaskedChange}
          />
        );
      }
      return (
        <Input
          value={MASKED_SECRET_DISPLAY}
          disabled={controlDisabled}
          readOnly={locked}
          onFocus={selectSecretMaskOnFocus}
          onChange={handleMaskedChange}
          autoComplete="off"
        />
      );
    }

    if (visible) {
      const plainValue = pristineSaved ? (revealed ?? '') : draft;
      if (multiline) {
        return (
          <Input.TextArea
            value={plainValue}
            placeholder={secretPlaceholder(field)}
            disabled={controlDisabled}
            autoSize={{ minRows: 2, maxRows: 6 }}
            onChange={(event) => emitSecretChange(event.target.value)}
          />
        );
      }
      return (
        <Input
          value={plainValue}
          placeholder={secretPlaceholder(field)}
          disabled={controlDisabled}
          onChange={(event) => emitSecretChange(event.target.value)}
          autoComplete="new-password"
        />
      );
    }

    if (multiline) {
      return (
        <Input.TextArea
          value={draft}
          placeholder={secretPlaceholder(field)}
          disabled={controlDisabled}
          autoSize={{ minRows: 2, maxRows: 6 }}
          onChange={(event) => {
            setVisibleSecrets((current) => ({ ...current, [key]: true }));
            emitSecretChange(event.target.value);
          }}
        />
      );
    }
    return (
      <Input
        type="password"
        value={draft}
        placeholder={secretPlaceholder(field)}
        disabled={controlDisabled}
        onChange={(event) => emitSecretChange(event.target.value)}
        autoComplete="new-password"
      />
    );
  };

  const renderControl = (field: PluginTaskFieldDef) => {
    if (isTaskSecretField(field)) return renderSecretControl(field);
    const value = values[field.key];
    const controlDisabled = disabled;
    switch (field.type) {
      case 'textarea':
        return (
          <Input.TextArea
            value={String(value ?? '')}
            placeholder={field.placeholder}
            disabled={controlDisabled}
            autoSize={{ minRows: 2, maxRows: 6 }}
            onChange={(event) => onValueChange(field.key, event.target.value)}
          />
        );
      case 'number':
        return (
          <InputNumber
            className={styles.numberInput}
            value={typeof value === 'number' ? value : null}
            min={field.min ?? undefined}
            max={field.max ?? undefined}
            suffix={field.unit || undefined}
            placeholder={field.placeholder}
            disabled={controlDisabled}
            onChange={(next) => onValueChange(field.key, next ?? null)}
          />
        );
      case 'switch':
        return (
          <Switch
            checked={Boolean(value)}
            disabled={controlDisabled}
            onChange={(checked) => onValueChange(field.key, checked)}
          />
        );
      case 'select':
        return (
          <Select
            className={styles.wideControl}
            value={typeof value === 'string' && value ? value : undefined}
            placeholder={field.placeholder}
            options={field.options ?? []}
            disabled={controlDisabled}
            popupMatchSelectWidth={false}
            onChange={(next) => onValueChange(field.key, next)}
          />
        );
      case 'segmented':
        return (
          <SegmentedTabs<string>
            block
            value={typeof value === 'string' ? value : ''}
            ariaLabel={field.label}
            options={field.options ?? []}
            disabled={controlDisabled}
            onChange={(next) => onValueChange(field.key, next)}
          />
        );
      case 'multiselect':
        return (
          <Select
            className={styles.wideControl}
            mode="multiple"
            value={Array.isArray(value) ? value.map(String) : []}
            placeholder={field.placeholder}
            options={field.options ?? []}
            disabled={controlDisabled}
            popupMatchSelectWidth={false}
            onChange={(next) => onValueChange(field.key, next)}
          />
        );
      default:
        return (
          <Input
            value={String(value ?? '')}
            placeholder={field.placeholder}
            disabled={controlDisabled}
            onChange={(event) => onValueChange(field.key, event.target.value)}
          />
        );
    }
  };

  const renderFieldLabel = (field: PluginTaskFieldDef) => (
    <div className={styles.fieldLabel}>
      <span>{field.label}</span>
      {field.required ? <span className={styles.requiredMark}>*</span> : null}
    </div>
  );

  const renderField = (field: PluginTaskFieldDef) => {
    const inlineActions = actions.filter((action) => (
      action.placement === 'inline' && action.attachToField === field.key
    ));
    const description = field.description ? (
      <div className={styles.fieldDescription}>{field.description}</div>
    ) : null;
    if (field.type === 'switch') {
      return (
        <div className={styles.fieldRow} key={field.key}>
          <div className={`${styles.fieldHeader} ${styles.fieldHeaderSwitch}`}>
            {renderFieldLabel(field)}
            <div className={styles.fieldHeaderMeta}>
              {inlineActions.length > 0 ? (
                <div className={styles.inlineActions}>
                  {inlineActions.map(renderActionButton)}
                </div>
              ) : null}
              {renderControl(field)}
            </div>
          </div>
          {description}
        </div>
      );
    }
    const secretToggle = isTaskSecretField(field) ? renderSecretToggle(field) : null;
    const secretAction = isTaskSecretField(field) ? renderSecretAction(field) : null;
    const hasControlActions = Boolean(secretToggle)
      || Boolean(secretAction)
      || inlineActions.length > 0;
    return (
      <div className={styles.fieldRow} key={field.key}>
        <div className={styles.fieldHeader}>
          {renderFieldLabel(field)}
        </div>
        <div className={styles.fieldControl}>
          <div className={styles.controlWithAction}>
            <div className={styles.controlMain}>{renderControl(field)}</div>
            {hasControlActions ? (
              <div className={styles.inlineActions}>
                {secretToggle}
                {secretAction}
                {inlineActions.map(renderActionButton)}
              </div>
            ) : null}
          </div>
          {isTaskSecretField(field) ? renderSecretHint(field) : null}
        </div>
        {description}
      </div>
    );
  };

  const statusEntries = React.useMemo(() => {
    const declaredKeys = new Set(statusFields.map((status) => status.key));
    const declared = statusFields
      .filter((status) => statusSummary[status.key] !== undefined)
      .map((status) => ({ key: status.key, label: status.label, value: statusSummary[status.key] }));
    const extras = Object.entries(statusSummary)
      .filter(([key]) => !declaredKeys.has(key))
      .map(([key, value]) => ({ key, label: key, value }));
    return [...declared, ...extras].slice(0, 8);
  }, [statusFields, statusSummary]);

  const feedbackNotice = React.useMemo(() => {
    if (feedback?.error) {
      return <InlineNotice type="error" title={feedback.error} />;
    }
    if (!feedback) return null;
    const outcome = feedback.outcome;
    const type = outcome.success
      ? 'success'
      : outcome.error
        ? 'error'
        : outcome.level === 'warning'
          ? 'warning'
          : 'info';
    const title = outcome.message
      || outcome.error
      || (outcome.success
        ? t('plugins.tasks.feedback.success')
        : t('plugins.tasks.feedback.failed'));
    const qrSource = outcome.qrText ? encodeQrSvgDataUrl(outcome.qrText) : null;
    return (
      <div className={styles.feedback}>
        <InlineNotice
          type={type}
          title={title}
          description={outcome.error && outcome.message ? outcome.error : undefined}
        />
        {qrSource || outcome.imageDataUrl ? (
          <div className={styles.feedbackMedia}>
            {qrSource ? (
              <img className={styles.qrImage} src={qrSource} alt={t('plugins.tasks.feedback.qrAlt')} />
            ) : null}
            {outcome.imageDataUrl ? (
              <img
                className={styles.previewImage}
                src={outcome.imageDataUrl}
                alt={t('plugins.tasks.feedback.imageAlt')}
              />
            ) : null}
          </div>
        ) : null}
      </div>
    );
  }, [feedback, t]);

  return (
    <div className={[styles.form, className].filter(Boolean).join(' ')}>
      {statusEntries.length > 0 ? (
        <div className={styles.statusBar}>
          {statusEntries.map((status) => (
            <span className={styles.statusItem} key={status.key}>
              <span className={styles.statusLabel}>{status.label}</span>
              <span className={styles.statusValue}>{status.value}</span>
            </span>
          ))}
        </div>
      ) : null}
      {feedbackNotice}
      {fields.length === 0 ? (
        <div className={styles.emptyFields}>{t('plugins.tasks.config.noFields')}</div>
      ) : (
        <>
          {basicFields.length > 0 ? (
            <div className={styles.fieldList}>{basicFields.map(renderField)}</div>
          ) : null}
          {advancedFields.length > 0 ? (
            <div className={styles.advancedBlock}>
              <button
                type="button"
                className={styles.advancedToggle}
                aria-expanded={advancedOpen}
                onClick={() => setAdvancedOpen((current) => !current)}
              >
                {advancedOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <span>{t('plugins.tasks.form.advanced')}</span>
                <span className={styles.advancedCount}>{advancedFields.length}</span>
              </button>
              {advancedOpen ? (
                <div className={styles.fieldList}>{advancedFields.map(renderField)}</div>
              ) : null}
            </div>
          ) : null}
        </>
      )}
      {footerActions.length > 0 ? (
        <div className={styles.footerActions}>{footerActions.map(renderActionButton)}</div>
      ) : null}
    </div>
  );
};

export default TaskDeclarativeForm;
