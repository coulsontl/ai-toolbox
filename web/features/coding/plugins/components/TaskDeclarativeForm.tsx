import React from 'react';
import {
  Button,
  Input,
  InputNumber,
  Popconfirm,
  Select,
  Switch,
} from '@/ui';
import { ChevronDown, ChevronRight } from 'lucide-react';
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
import { isFieldVisible } from '../utils/taskHelpers';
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
  actions?: PluginTaskActionDef[];
  onAction?: (action: PluginTaskActionDef) => void | Promise<void>;
  actionBusyId?: string | null;
  statusFields?: PluginTaskStatusFieldDef[];
  statusSummary?: Record<string, string>;
  feedback?: TaskActionFeedback | null;
  disabled?: boolean;
  className?: string;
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
  const hasActiveCooldown = Object.values(cooldowns).some((until) => until > now);

  React.useEffect(() => {
    if (!hasActiveCooldown) return undefined;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [hasActiveCooldown]);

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

  const renderSecretAction = (field: PluginTaskFieldDef) => {
    if (savedSecretsLocked) return null;
    const saved = Boolean(savedSecrets[field.key]);
    const cleared = clearSecrets.includes(field.key);
    if (!saved && !cleared) return null;
    return (
      <button
        type="button"
        className={styles.secretButton}
        onClick={() => onClearSecretChange(field.key, !cleared)}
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

  const renderControl = (field: PluginTaskFieldDef) => {
    const value = values[field.key];
    const secret = Boolean(field.secret);
    const controlDisabled = disabled;
    switch (field.type) {
      case 'password':
        return (
          <Input.Password
            value={secretValues[field.key] ?? ''}
            placeholder={secretPlaceholder(field)}
            disabled={controlDisabled}
            onChange={(event) => onSecretChange(field.key, event.target.value)}
            autoComplete="new-password"
          />
        );
      case 'textarea':
        return (
          <Input.TextArea
            value={secret ? secretValues[field.key] ?? '' : String(value ?? '')}
            placeholder={secret ? secretPlaceholder(field) : field.placeholder}
            disabled={controlDisabled}
            autoSize={{ minRows: 2, maxRows: 6 }}
            onChange={(event) => (
              secret
                ? onSecretChange(field.key, event.target.value)
                : onValueChange(field.key, event.target.value)
            )}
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
        if (secret) {
          return (
            <Input.Password
              value={secretValues[field.key] ?? ''}
              placeholder={secretPlaceholder(field)}
              disabled={controlDisabled}
              onChange={(event) => onSecretChange(field.key, event.target.value)}
              autoComplete="new-password"
            />
          );
        }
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
    const secretAction = field.secret ? renderSecretAction(field) : null;
    return (
      <div className={styles.fieldRow} key={field.key}>
        <div className={styles.fieldHeader}>
          {renderFieldLabel(field)}
          {secretAction ? (
            <div className={styles.fieldHeaderMeta}>{secretAction}</div>
          ) : null}
        </div>
        <div className={styles.fieldControl}>
          <div className={inlineActions.length > 0 ? styles.controlWithAction : undefined}>
            <div className={styles.controlMain}>{renderControl(field)}</div>
            {inlineActions.length > 0 ? (
              <div className={styles.inlineActions}>
                {inlineActions.map(renderActionButton)}
              </div>
            ) : null}
          </div>
          {field.secret ? renderSecretHint(field) : null}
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
