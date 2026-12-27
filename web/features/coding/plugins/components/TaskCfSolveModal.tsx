import React from 'react';
import {
  App,
  AppButton,
  AppIconButton,
  AppSwitch,
  Dropdown,
  InlineNotice,
  Input,
  InputNumber,
  Modal,
  SegmentedTabs,
  Select,
} from '@/ui';
import {
  ArrowDown,
  ArrowUp,
  ChevronDown,
  ChevronRight,
  Plus,
  Save,
  Trash2,
  TriangleAlert,
  X,
  Zap,
} from 'lucide-react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import { WIDE_WORKBENCH_MODAL_WIDTH } from '@/components/common/modalLayout';
import {
  getPluginTaskCaptchaSettings,
  savePluginTaskCaptchaSettings,
  testPluginTaskCaptchaSettings,
  type PluginTaskCaptchaActionConfig,
  type PluginTaskCaptchaBodyType,
  type PluginTaskCaptchaHttpMethod,
  type PluginTaskCaptchaKeyValue,
  type PluginTaskCaptchaProbeConfig,
  type PluginTaskCaptchaProbeParseConfig,
  type PluginTaskCaptchaRequestTemplate,
  type PluginTaskCaptchaResultParseConfig,
  type PluginTaskCaptchaServicePreset,
  type PluginTaskCaptchaSettings,
  type PluginTaskCaptchaSettingsPatch,
  type PluginTaskCaptchaTestResult,
  type ProxySelection,
} from '@/services';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  CAPTCHA_PROXY_MODES,
  CAPTCHA_PROXY_PROTOCOLS,
  buildCaptchaProxyPatchSelection,
  filterCaptchaProxyProfiles,
  isCaptchaProxySelectionValid,
  normalizeCaptchaProxySelection,
} from '../utils/captchaProxyHelpers';
import {
  CAPTCHA_ALLOWED_VARIABLES,
  CAPTCHA_BODY_TYPES,
  CAPTCHA_HTTP_METHODS,
  DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
  DEFAULT_CAPTCHA_TIMEOUT_SECS,
  MAX_CAPTCHA_POLL_INTERVAL_MS,
  MAX_CAPTCHA_SERVICES,
  MAX_CAPTCHA_TIMEOUT_SECS,
  MIN_CAPTCHA_POLL_INTERVAL_MS,
  MIN_CAPTCHA_TIMEOUT_SECS,
  buildCaptchaServicePatch,
  buildServiceDraftFeedbackKey,
  captchaServiceDraftFromView,
  createCustomCaptchaServiceDraft,
  createFlareSolverrCaptchaServiceDraft,
  joinCommaValues,
  joinLines,
  moveCaptchaService,
  splitCommaValues,
  splitLines,
  summarizeServiceHost,
  validateCaptchaServiceDraft,
  type CaptchaCapability,
  type CaptchaServiceDraft,
  type CaptchaServiceValidationIssue,
} from '../utils/captchaServiceHelpers';
import {
  buildCaptchaSettingsFeedbackKey,
  isCaptchaEnabledWithoutService,
} from '../utils/captchaSettingsHelpers';
import ChannelProxySelect from './ChannelProxySelect';
import styles from './TaskCfSolveModal.module.less';

type CapabilityTab = 'turnstile' | 'cfClearance' | 'probe';

const BODY_PLACEHOLDERS: Record<Exclude<PluginTaskCaptchaBodyType, 'none'>, string> = {
  json: '{\n  "url": "{{url}}"\n}',
  form: 'url={{url}}&sitekey={{sitekey}}',
  raw: '',
};

const combineClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

const capabilityLabel = (capability: CaptchaCapability, t: TFunction): string => {
  switch (capability) {
    case 'turnstile':
      return t('plugins.tasks.captcha.tabTurnstile');
    case 'cfClearance':
      return t('plugins.tasks.captcha.tabCfClearance');
    case 'probe':
      return t('plugins.tasks.captcha.tabProbe');
  }
};

const PROTOCOL_ISSUE_CODES: ReadonlySet<CaptchaServiceValidationIssue['code']> = new Set([
  'noCapabilityEnabled',
  'submitUrlRequired',
  'jsonBodyInvalid',
  'pollIntervalInvalid',
  'pollUrlRequired',
  'pollTaskIdPathsRequired',
  'tokenPathsRequired',
  'cookieValuePathsRequired',
  'probeUrlRequired',
  'unknownVariable',
  'apiKeyRequired',
]);

const isProtocolValidationIssue = (issue: CaptchaServiceValidationIssue): boolean =>
  Boolean(issue.capability) || PROTOCOL_ISSUE_CODES.has(issue.code);

const bodyTypeLabel = (bodyType: PluginTaskCaptchaBodyType, t: TFunction): string => {
  switch (bodyType) {
    case 'none':
      return t('plugins.tasks.captcha.bodyTypeNone');
    case 'json':
      return t('plugins.tasks.captcha.bodyTypeJson');
    case 'form':
      return t('plugins.tasks.captcha.bodyTypeForm');
    case 'raw':
      return t('plugins.tasks.captcha.bodyTypeRaw');
  }
};

const presetBadgeLabel = (preset: PluginTaskCaptchaServicePreset, t: TFunction): string => {
  if (preset === 'flaresolverr') {
    return t('plugins.tasks.captcha.presetBadgeFlareSolverr');
  }
  return t('plugins.tasks.captcha.presetBadgeCustom');
};

const serviceDisplayName = (service: Pick<CaptchaServiceDraft, 'name'>, t: TFunction): string =>
  service.name.trim() || t('plugins.tasks.captcha.unnamedService');

const parseFieldLabel = (
  field:
    | keyof PluginTaskCaptchaResultParseConfig
    | keyof PluginTaskCaptchaProbeParseConfig,
  t: TFunction,
): string => {
  switch (field) {
    case 'taskIdPaths':
      return t('plugins.tasks.captcha.parse.taskIdPaths');
    case 'statusPaths':
      return t('plugins.tasks.captcha.parse.statusPaths');
    case 'tokenPaths':
      return t('plugins.tasks.captcha.parse.tokenPaths');
    case 'cookieValuePaths':
      return t('plugins.tasks.captcha.parse.cookieValuePaths');
    case 'errorFlagPaths':
      return t('plugins.tasks.captcha.parse.errorFlagPaths');
    case 'successFlagPaths':
      return t('plugins.tasks.captcha.parse.successFlagPaths');
    case 'successFlagValues':
      return t('plugins.tasks.captcha.parse.successFlagValues');
    case 'errorCodePaths':
      return t('plugins.tasks.captcha.parse.errorCodePaths');
    case 'errorMessagePaths':
      return t('plugins.tasks.captcha.parse.errorMessagePaths');
    case 'successStatusValues':
      return t('plugins.tasks.captcha.parse.successStatusValues');
    case 'failureStatusValues':
      return t('plugins.tasks.captcha.parse.failureStatusValues');
    case 'userAgentPaths':
      return t('plugins.tasks.captcha.parse.userAgentPaths');
    case 'cookieNamePaths':
      return t('plugins.tasks.captcha.parse.cookieNamePaths');
    case 'cookieDomainPaths':
      return t('plugins.tasks.captcha.parse.cookieDomainPaths');
    case 'cookiePathPaths':
      return t('plugins.tasks.captcha.parse.cookiePathPaths');
    case 'cookieHttpOnlyPaths':
      return t('plugins.tasks.captcha.parse.cookieHttpOnlyPaths');
    case 'cookieSecurePaths':
      return t('plugins.tasks.captcha.parse.cookieSecurePaths');
    case 'proxyPaths':
      return t('plugins.tasks.captcha.parse.proxyPaths');
    case 'balancePaths':
      return t('plugins.tasks.captcha.parse.balancePaths');
    case 'quotaTotalPaths':
      return t('plugins.tasks.captcha.parse.quotaTotalPaths');
    case 'quotaUsedPaths':
      return t('plugins.tasks.captcha.parse.quotaUsedPaths');
    case 'dailyLimitPaths':
      return t('plugins.tasks.captcha.parse.dailyLimitPaths');
    case 'dailyUsedPaths':
      return t('plugins.tasks.captcha.parse.dailyUsedPaths');
  }
};

const describeValidationIssue = (
  issue: CaptchaServiceValidationIssue,
  t: TFunction,
): string => {
  switch (issue.code) {
    case 'nameRequired':
      return t('plugins.tasks.captcha.validation.nameRequired');
    case 'baseUrlInvalid':
      return t('plugins.tasks.captcha.baseUrlInvalid');
    case 'timeoutInvalid':
      return t('plugins.tasks.captcha.timeoutInvalid');
    case 'noCapabilityEnabled':
      return t('plugins.tasks.captcha.validation.capabilityRequired');
    case 'submitUrlRequired':
      return t('plugins.tasks.captcha.validation.submitUrlRequired', {
        capability: capabilityLabel(issue.capability ?? 'turnstile', t),
      });
    case 'jsonBodyInvalid':
      return t('plugins.tasks.captcha.validation.jsonBodyInvalid', {
        capability: capabilityLabel(issue.capability ?? 'turnstile', t),
      });
    case 'pollIntervalInvalid':
      return t('plugins.tasks.captcha.validation.pollIntervalInvalid');
    case 'pollUrlRequired':
      return t('plugins.tasks.captcha.validation.pollUrlRequired');
    case 'pollTaskIdPathsRequired':
      return t('plugins.tasks.captcha.validation.pollTaskIdPathsRequired');
    case 'tokenPathsRequired':
      return t('plugins.tasks.captcha.validation.tokenPathsRequired');
    case 'cookieValuePathsRequired':
      return t('plugins.tasks.captcha.validation.cookieValuePathsRequired');
    case 'probeUrlRequired':
      return t('plugins.tasks.captcha.validation.probeUrlRequired');
    case 'unknownVariable':
      return t('plugins.tasks.captcha.validation.unknownVariable', {
        variable: issue.variable ?? '',
      });
    case 'apiKeyRequired':
      return t('plugins.tasks.captcha.apiKeyRequired');
  }
};

const captchaErrorTitle = (errorCode: string, t: TFunction): string | null => {
  switch (errorCode) {
    case 'ERROR_KEY_DOES_NOT_EXIST':
      return t('plugins.tasks.captcha.errors.keyDoesNotExist');
    case 'ERROR_KEY_DENIED_ACCESS':
      return t('plugins.tasks.captcha.errors.keyDeniedAccess');
    case 'ERROR_ACCOUNT_EXPIRED':
      return t('plugins.tasks.captcha.errors.accountExpired');
    case 'ERROR_ZERO_BALANCE':
      return t('plugins.tasks.captcha.errors.zeroBalance');
    case 'ERROR_DAILY_LIMIT':
      return t('plugins.tasks.captcha.errors.dailyLimit');
    case 'ERROR_RATE_LIMIT':
      return t('plugins.tasks.captcha.errors.rateLimit');
    case 'ERROR_CONCURRENCY_LIMIT':
      return t('plugins.tasks.captcha.errors.concurrencyLimit');
    case 'ERROR_NO_SLOT_AVAILABLE':
      return t('plugins.tasks.captcha.errors.noSlotAvailable');
    case 'ERROR_SERVICE_UNAVAILABLE':
      return t('plugins.tasks.captcha.errors.serviceUnavailable');
    case 'ERROR_WRONG_PAGEURL':
      return t('plugins.tasks.captcha.errors.wrongPageUrl');
    case 'ERROR_WRONG_CAPTCHA_ID':
      return t('plugins.tasks.captcha.errors.wrongCaptchaId');
    case 'ERROR_PROXY_REQUIRED':
      return t('plugins.tasks.captcha.errors.proxyRequired');
    case 'ERROR_CF_CLEARANCE_FAILED':
      return t('plugins.tasks.captcha.errors.cfClearanceFailed');
    case 'ERROR_TIMEOUT':
      return t('plugins.tasks.captcha.errors.timeout');
    case 'ERROR_CAPTCHA_UNSOLVABLE':
      return t('plugins.tasks.captcha.errors.captchaUnsolvable');
    default:
      return null;
  }
};

interface KeyValueListEditorProps {
  label: string;
  rows: PluginTaskCaptchaKeyValue[];
  addLabel: string;
  emptyLabel: string;
  namePlaceholder: string;
  valuePlaceholder: string;
  removeLabel: string;
  ariaPrefix: string;
  disabled: boolean;
  onChange: (rows: PluginTaskCaptchaKeyValue[]) => void;
}

const KeyValueListEditor: React.FC<KeyValueListEditorProps> = ({
  label,
  rows,
  addLabel,
  emptyLabel,
  namePlaceholder,
  valuePlaceholder,
  removeLabel,
  ariaPrefix,
  disabled,
  onChange,
}) => (
  <div className={styles.kvSection}>
    <div className={styles.kvHeader}>
      <span className={styles.fieldLabel}>{label}</span>
      <AppButton
        size="sm"
        variant="ghost"
        icon={<Plus size={13} aria-hidden="true" />}
        disabled={disabled}
        onClick={() => onChange([...rows, { name: '', value: '' }])}
      >
        {addLabel}
      </AppButton>
    </div>
    {rows.length === 0 ? (
      <span className={styles.kvEmpty}>{emptyLabel}</span>
    ) : (
      <div className={styles.kvRows}>
        {rows.map((row, index) => (
          <div className={styles.kvRow} key={index}>
            <Input
              size="small"
              className={styles.monoInput}
              value={row.name}
              placeholder={namePlaceholder}
              aria-label={`${ariaPrefix} ${label} ${index + 1} ${namePlaceholder}`}
              disabled={disabled}
              onChange={(event) => {
                const nextName = event.target.value;
                onChange(rows.map((item, rowIndex) => (
                  rowIndex === index ? { ...item, name: nextName } : item
                )));
              }}
            />
            <Input
              size="small"
              className={styles.monoInput}
              value={row.value}
              placeholder={valuePlaceholder}
              aria-label={`${ariaPrefix} ${label} ${index + 1} ${valuePlaceholder}`}
              disabled={disabled}
              onChange={(event) => {
                const nextValue = event.target.value;
                onChange(rows.map((item, rowIndex) => (
                  rowIndex === index ? { ...item, value: nextValue } : item
                )));
              }}
            />
            <AppIconButton
              size="sm"
              danger
              icon={<Trash2 size={13} aria-hidden="true" />}
              title={removeLabel}
              disabled={disabled}
              onClick={() => onChange(rows.filter((_, rowIndex) => rowIndex !== index))}
            />
          </div>
        ))}
      </div>
    )}
  </div>
);

interface RequestTemplateEditorProps {
  template: PluginTaskCaptchaRequestTemplate;
  ariaPrefix: string;
  disabled: boolean;
  onChange: (next: PluginTaskCaptchaRequestTemplate) => void;
}

const RequestTemplateEditor: React.FC<RequestTemplateEditorProps> = ({
  template,
  ariaPrefix,
  disabled,
  onChange,
}) => {
  const { t } = useTranslation();
  const methodOptions = React.useMemo(
    () => CAPTCHA_HTTP_METHODS.map((method) => ({ value: method, label: method })),
    [],
  );
  const bodyTypeOptions = React.useMemo(
    () => CAPTCHA_BODY_TYPES.map((bodyType) => ({
      value: bodyType,
      label: bodyTypeLabel(bodyType, t),
    })),
    [t],
  );
  const bodyPlaceholder = template.bodyType === 'none'
    ? ''
    : template.bodyType === 'raw'
      ? t('plugins.tasks.captcha.bodyRawPlaceholder')
      : BODY_PLACEHOLDERS[template.bodyType];

  return (
    <div className={styles.templateEditor}>
      <div className={styles.templateTopRow}>
        <label className={styles.templateField}>
          <span className={styles.fieldLabel}>{t('plugins.tasks.captcha.requestMethod')}</span>
          <Select<PluginTaskCaptchaHttpMethod>
            size="small"
            className={styles.methodSelect}
            value={template.method}
            options={methodOptions}
            popupMatchSelectWidth={false}
            disabled={disabled}
            aria-label={`${ariaPrefix} ${t('plugins.tasks.captcha.requestMethod')}`}
            onChange={(method) => onChange({ ...template, method })}
          />
        </label>
        <label className={styles.templateFieldGrow}>
          <span className={styles.fieldLabel}>{t('plugins.tasks.captcha.requestUrl')}</span>
          <Input
            size="small"
            className={styles.monoInput}
            value={template.url}
            placeholder="{{baseUrl}}/path"
            spellCheck={false}
            disabled={disabled}
            aria-label={`${ariaPrefix} ${t('plugins.tasks.captcha.requestUrl')}`}
            onChange={(event) => onChange({ ...template, url: event.target.value })}
          />
        </label>
      </div>

      <KeyValueListEditor
        label={t('plugins.tasks.captcha.headers')}
        rows={template.headers}
        addLabel={t('plugins.tasks.captcha.addHeader')}
        emptyLabel={t('plugins.tasks.captcha.noHeaders')}
        namePlaceholder={t('plugins.tasks.captcha.headerNamePlaceholder')}
        valuePlaceholder={t('plugins.tasks.captcha.headerValuePlaceholder')}
        removeLabel={t('plugins.tasks.captcha.removeRow')}
        ariaPrefix={ariaPrefix}
        disabled={disabled}
        onChange={(headers) => onChange({ ...template, headers })}
      />

      <KeyValueListEditor
        label={t('plugins.tasks.captcha.query')}
        rows={template.query}
        addLabel={t('plugins.tasks.captcha.addQuery')}
        emptyLabel={t('plugins.tasks.captcha.noQuery')}
        namePlaceholder={t('plugins.tasks.captcha.queryNamePlaceholder')}
        valuePlaceholder={t('plugins.tasks.captcha.queryValuePlaceholder')}
        removeLabel={t('plugins.tasks.captcha.removeRow')}
        ariaPrefix={ariaPrefix}
        disabled={disabled}
        onChange={(query) => onChange({ ...template, query })}
      />

      <div className={styles.templateField}>
        <span className={styles.fieldLabel}>{t('plugins.tasks.captcha.bodyType')}</span>
        <SegmentedTabs<PluginTaskCaptchaBodyType>
          value={template.bodyType}
          options={bodyTypeOptions}
          disabled={disabled}
          ariaLabel={`${ariaPrefix} ${t('plugins.tasks.captcha.bodyType')}`}
          onChange={(bodyType) => {
            if (bodyType === template.bodyType) return;
            onChange({
              ...template,
              bodyType,
              body: bodyType === 'none' ? '' : template.body,
            });
          }}
        />
      </div>

      {template.bodyType !== 'none' ? (
        <label className={styles.templateField}>
          <span className={styles.fieldLabel}>{t('plugins.tasks.captcha.bodyContent')}</span>
          <Input.TextArea
            className={styles.monoInput}
            autoSize={{ minRows: 4, maxRows: 10 }}
            value={template.body}
            placeholder={bodyPlaceholder}
            spellCheck={false}
            disabled={disabled}
            aria-label={`${ariaPrefix} ${t('plugins.tasks.captcha.bodyContent')}`}
            onChange={(event) => onChange({ ...template, body: event.target.value })}
          />
        </label>
      ) : null}
    </div>
  );
};

interface PathsFieldProps {
  label: string;
  value: string[];
  disabled: boolean;
  placeholder?: string;
  onChange: (next: string[]) => void;
}

/**
 * Multi-line JSONPath editor. It keeps the raw text locally so pressing Enter
 * to start a new line is not swallowed before the next path is typed, while
 * still syncing external draft changes (service switches, reloads).
 */
const PathsField: React.FC<PathsFieldProps> = ({
  label,
  value,
  disabled,
  placeholder = '$.path',
  onChange,
}) => {
  const [text, setText] = React.useState(() => joinLines(value));
  const lastCommittedRef = React.useRef(joinLines(value));

  React.useEffect(() => {
    const joined = joinLines(value);
    if (joined !== lastCommittedRef.current) {
      lastCommittedRef.current = joined;
      setText(joined);
    }
  }, [value]);

  return (
    <label className={styles.parseField}>
      <span className={styles.fieldLabel}>{label}</span>
      <Input.TextArea
        className={styles.monoInput}
        autoSize={{ minRows: 2, maxRows: 6 }}
        value={text}
        placeholder={placeholder}
        spellCheck={false}
        disabled={disabled}
        aria-label={label}
        onChange={(event) => {
          const nextText = event.target.value;
          setText(nextText);
          const nextValue = splitLines(nextText);
          lastCommittedRef.current = joinLines(nextValue);
          onChange(nextValue);
        }}
      />
    </label>
  );
};

interface CommaValuesFieldProps {
  label: string;
  value: string[];
  disabled: boolean;
  placeholder?: string;
  onChange: (next: string[]) => void;
}

/** Comma-separated value editor (status / flag values) with local raw text. */
const CommaValuesField: React.FC<CommaValuesFieldProps> = ({
  label,
  value,
  disabled,
  placeholder = 'ready, success',
  onChange,
}) => {
  const [text, setText] = React.useState(() => joinCommaValues(value));
  const lastCommittedRef = React.useRef(joinCommaValues(value));

  React.useEffect(() => {
    const joined = joinCommaValues(value);
    if (joined !== lastCommittedRef.current) {
      lastCommittedRef.current = joined;
      setText(joined);
    }
  }, [value]);

  return (
    <label className={styles.parseField}>
      <span className={styles.fieldLabel}>{label}</span>
      <Input
        size="small"
        className={styles.monoInput}
        value={text}
        placeholder={placeholder}
        spellCheck={false}
        disabled={disabled}
        aria-label={label}
        onChange={(event) => {
          const nextText = event.target.value;
          setText(nextText);
          const nextValue = splitCommaValues(nextText);
          lastCommittedRef.current = joinCommaValues(nextValue);
          onChange(nextValue);
        }}
      />
    </label>
  );
};

interface ActionCapabilityPanelProps {
  capability: 'turnstile' | 'cfClearance';
  action: PluginTaskCaptchaActionConfig;
  disabled: boolean;
  onChange: (next: PluginTaskCaptchaActionConfig) => void;
}

const ActionCapabilityPanel: React.FC<ActionCapabilityPanelProps> = ({
  capability,
  action,
  disabled,
  onChange,
}) => {
  const { t } = useTranslation();
  const [advancedOpen, setAdvancedOpen] = React.useState(false);
  const title = capability === 'turnstile'
    ? t('plugins.tasks.captcha.turnstileTitle')
    : t('plugins.tasks.captcha.cfClearanceTitle');
  const enableHint = capability === 'turnstile'
    ? t('plugins.tasks.captcha.turnstileEnableHint')
    : t('plugins.tasks.captcha.cfClearanceEnableHint');

  const updateSubmit = (submit: PluginTaskCaptchaRequestTemplate) => {
    onChange({ ...action, submit });
  };
  const updatePoll = (patch: Partial<PluginTaskCaptchaActionConfig['poll']>) => {
    onChange({ ...action, poll: { ...action.poll, ...patch } });
  };
  const updateParse = (patch: Partial<PluginTaskCaptchaResultParseConfig>) => {
    onChange({ ...action, parse: { ...action.parse, ...patch } });
  };

  return (
    <section className={styles.capabilityPanel}>
      <div className={styles.capabilityHeader}>
        <div className={styles.capabilityHeaderText}>
          <h4 className={styles.capabilityTitle}>{title}</h4>
          <span className={styles.fieldHelper}>{enableHint}</span>
        </div>
        <AppSwitch
          size="md"
          checked={action.enabled}
          disabled={disabled}
          ariaLabel={title}
          onChange={(checked) => onChange({ ...action, enabled: checked })}
        />
      </div>

      {!action.enabled ? (
        <p className={styles.capabilityDisabledHint}>
          {t('plugins.tasks.captcha.capabilityDisabledHint')}
        </p>
      ) : (
        <>
          <section className={styles.subsection}>
            <h5 className={styles.subsectionTitle}>
              {t('plugins.tasks.captcha.submitSection')}
            </h5>
            <RequestTemplateEditor
              template={action.submit}
              ariaPrefix={`${title} ${t('plugins.tasks.captcha.submitSection')}`}
              disabled={disabled}
              onChange={updateSubmit}
            />
          </section>

          <section className={styles.subsection}>
            <div className={styles.subsectionHeader}>
              <div className={styles.capabilityHeaderText}>
                <h5 className={styles.subsectionTitle}>
                  {t('plugins.tasks.captcha.pollSection')}
                </h5>
                <span className={styles.fieldHelper}>
                  {t('plugins.tasks.captcha.pollEnableHint')}
                </span>
              </div>
              <AppSwitch
                size="sm"
                checked={action.poll.enabled}
                disabled={disabled}
                ariaLabel={t('plugins.tasks.captcha.pollSection')}
                onChange={(checked) => updatePoll({ enabled: checked })}
              />
            </div>
            {action.poll.enabled ? (
              <>
                <label className={styles.inlineNumberField}>
                  <span className={styles.fieldLabel}>
                    {t('plugins.tasks.captcha.pollInterval')}
                  </span>
                  <div className={styles.numberInputWithHint}>
                    <InputNumber
                      size="small"
                      className={styles.numberInput}
                      min={MIN_CAPTCHA_POLL_INTERVAL_MS}
                      max={MAX_CAPTCHA_POLL_INTERVAL_MS}
                      step={100}
                      precision={0}
                      value={action.poll.intervalMs}
                      suffix={t('plugins.tasks.captcha.pollIntervalUnit')}
                      aria-label={t('plugins.tasks.captcha.pollInterval')}
                      onChange={(value) => updatePoll({
                        intervalMs: typeof value === 'number'
                          ? value
                          : DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
                      })}
                    />
                    <span className={styles.fieldHelper}>
                      {t('plugins.tasks.captcha.pollIntervalHint')}
                    </span>
                  </div>
                </label>
                <div className={styles.pollRequestBlock}>
                  <h6 className={styles.minorTitle}>
                    {t('plugins.tasks.captcha.pollRequestTitle')}
                  </h6>
                  <RequestTemplateEditor
                    template={action.poll.request}
                    ariaPrefix={`${title} ${t('plugins.tasks.captcha.pollRequestTitle')}`}
                    disabled={disabled}
                    onChange={(request) => updatePoll({ request })}
                  />
                </div>
              </>
            ) : null}
          </section>

          <section className={styles.subsection}>
            <div className={styles.subsectionHeader}>
              <div className={styles.capabilityHeaderText}>
                <h5 className={styles.subsectionTitle}>
                  {t('plugins.tasks.captcha.parseSection')}
                </h5>
                <span className={styles.fieldHelper}>
                  {t('plugins.tasks.captcha.parseHint')}
                </span>
              </div>
            </div>
            <div className={styles.parseGrid}>
              <PathsField
                label={parseFieldLabel('taskIdPaths', t)}
                value={action.parse.taskIdPaths}
                disabled={disabled}
                onChange={(taskIdPaths) => updateParse({ taskIdPaths })}
              />
              <PathsField
                label={parseFieldLabel('statusPaths', t)}
                value={action.parse.statusPaths}
                disabled={disabled}
                onChange={(statusPaths) => updateParse({ statusPaths })}
              />
              {capability === 'turnstile' ? (
                <PathsField
                  label={parseFieldLabel('tokenPaths', t)}
                  value={action.parse.tokenPaths}
                  disabled={disabled}
                  onChange={(tokenPaths) => updateParse({ tokenPaths })}
                />
              ) : (
                <PathsField
                  label={parseFieldLabel('cookieValuePaths', t)}
                  value={action.parse.cookieValuePaths}
                  disabled={disabled}
                  onChange={(cookieValuePaths) => updateParse({ cookieValuePaths })}
                />
              )}
              <PathsField
                label={parseFieldLabel('errorFlagPaths', t)}
                value={action.parse.errorFlagPaths}
                disabled={disabled}
                onChange={(errorFlagPaths) => updateParse({ errorFlagPaths })}
              />
              <PathsField
                label={parseFieldLabel('successFlagPaths', t)}
                value={action.parse.successFlagPaths}
                disabled={disabled}
                onChange={(successFlagPaths) => updateParse({ successFlagPaths })}
              />
              <CommaValuesField
                label={parseFieldLabel('successFlagValues', t)}
                value={action.parse.successFlagValues}
                disabled={disabled}
                placeholder="true, 1"
                onChange={(successFlagValues) => updateParse({ successFlagValues })}
              />
              <PathsField
                label={parseFieldLabel('errorCodePaths', t)}
                value={action.parse.errorCodePaths}
                disabled={disabled}
                onChange={(errorCodePaths) => updateParse({ errorCodePaths })}
              />
              <PathsField
                label={parseFieldLabel('errorMessagePaths', t)}
                value={action.parse.errorMessagePaths}
                disabled={disabled}
                onChange={(errorMessagePaths) => updateParse({ errorMessagePaths })}
              />
            </div>

            <button
              type="button"
              className={styles.advancedToggle}
              aria-expanded={advancedOpen}
              disabled={disabled}
              onClick={() => setAdvancedOpen((current) => !current)}
            >
              {advancedOpen
                ? <ChevronDown size={14} aria-hidden="true" />
                : <ChevronRight size={14} aria-hidden="true" />}
              <span>{t('plugins.tasks.captcha.advancedFields')}</span>
            </button>

            {advancedOpen ? (
              <div className={styles.parseGrid}>
                <CommaValuesField
                  label={parseFieldLabel('successStatusValues', t)}
                  value={action.parse.successStatusValues}
                  disabled={disabled}
                  placeholder="ready, success, completed"
                  onChange={(successStatusValues) => updateParse({ successStatusValues })}
                />
                <CommaValuesField
                  label={parseFieldLabel('failureStatusValues', t)}
                  value={action.parse.failureStatusValues}
                  disabled={disabled}
                  placeholder="failed, error"
                  onChange={(failureStatusValues) => updateParse({ failureStatusValues })}
                />
                {capability === 'cfClearance' ? (
                  <PathsField
                    label={parseFieldLabel('tokenPaths', t)}
                    value={action.parse.tokenPaths}
                    disabled={disabled}
                    onChange={(tokenPaths) => updateParse({ tokenPaths })}
                  />
                ) : (
                  <PathsField
                    label={parseFieldLabel('cookieValuePaths', t)}
                    value={action.parse.cookieValuePaths}
                    disabled={disabled}
                    onChange={(cookieValuePaths) => updateParse({ cookieValuePaths })}
                  />
                )}
                <PathsField
                  label={parseFieldLabel('cookieNamePaths', t)}
                  value={action.parse.cookieNamePaths}
                  disabled={disabled}
                  onChange={(cookieNamePaths) => updateParse({ cookieNamePaths })}
                />
                <PathsField
                  label={parseFieldLabel('cookieDomainPaths', t)}
                  value={action.parse.cookieDomainPaths}
                  disabled={disabled}
                  onChange={(cookieDomainPaths) => updateParse({ cookieDomainPaths })}
                />
                <PathsField
                  label={parseFieldLabel('cookiePathPaths', t)}
                  value={action.parse.cookiePathPaths}
                  disabled={disabled}
                  onChange={(cookiePathPaths) => updateParse({ cookiePathPaths })}
                />
                <PathsField
                  label={parseFieldLabel('cookieHttpOnlyPaths', t)}
                  value={action.parse.cookieHttpOnlyPaths}
                  disabled={disabled}
                  onChange={(cookieHttpOnlyPaths) => updateParse({ cookieHttpOnlyPaths })}
                />
                <PathsField
                  label={parseFieldLabel('cookieSecurePaths', t)}
                  value={action.parse.cookieSecurePaths}
                  disabled={disabled}
                  onChange={(cookieSecurePaths) => updateParse({ cookieSecurePaths })}
                />
                <PathsField
                  label={parseFieldLabel('userAgentPaths', t)}
                  value={action.parse.userAgentPaths}
                  disabled={disabled}
                  onChange={(userAgentPaths) => updateParse({ userAgentPaths })}
                />
                <PathsField
                  label={parseFieldLabel('proxyPaths', t)}
                  value={action.parse.proxyPaths}
                  disabled={disabled}
                  onChange={(proxyPaths) => updateParse({ proxyPaths })}
                />
              </div>
            ) : null}
          </section>
        </>
      )}
    </section>
  );
};

interface ProbeCapabilityPanelProps {
  probe: PluginTaskCaptchaProbeConfig;
  disabled: boolean;
  onChange: (next: PluginTaskCaptchaProbeConfig) => void;
}

const ProbeCapabilityPanel: React.FC<ProbeCapabilityPanelProps> = ({
  probe,
  disabled,
  onChange,
}) => {
  const { t } = useTranslation();
  const updateParse = (patch: Partial<PluginTaskCaptchaProbeParseConfig>) => {
    onChange({ ...probe, parse: { ...probe.parse, ...patch } });
  };

  return (
    <section className={styles.capabilityPanel}>
      <div className={styles.capabilityHeader}>
        <div className={styles.capabilityHeaderText}>
          <h4 className={styles.capabilityTitle}>{t('plugins.tasks.captcha.tabProbe')}</h4>
          <span className={styles.fieldHelper}>
            {t('plugins.tasks.captcha.probeEnableHint')}
          </span>
        </div>
        <AppSwitch
          size="md"
          checked={probe.enabled}
          disabled={disabled}
          ariaLabel={t('plugins.tasks.captcha.tabProbe')}
          onChange={(checked) => onChange({ ...probe, enabled: checked })}
        />
      </div>

      {probe.enabled ? (
        <>
          <section className={styles.subsection}>
            <h5 className={styles.subsectionTitle}>
              {t('plugins.tasks.captcha.submitSection')}
            </h5>
            <RequestTemplateEditor
              template={probe.request}
              ariaPrefix={t('plugins.tasks.captcha.tabProbe')}
              disabled={disabled}
              onChange={(request) => onChange({ ...probe, request })}
            />
          </section>

          <section className={styles.subsection}>
            <div className={styles.subsectionHeader}>
              <div className={styles.capabilityHeaderText}>
                <h5 className={styles.subsectionTitle}>
                  {t('plugins.tasks.captcha.parseSection')}
                </h5>
                <span className={styles.fieldHelper}>
                  {t('plugins.tasks.captcha.parseHint')}
                </span>
              </div>
            </div>
            <div className={styles.parseGrid}>
              <PathsField
                label={parseFieldLabel('errorFlagPaths', t)}
                value={probe.parse.errorFlagPaths}
                disabled={disabled}
                onChange={(errorFlagPaths) => updateParse({ errorFlagPaths })}
              />
              <PathsField
                label={parseFieldLabel('successFlagPaths', t)}
                value={probe.parse.successFlagPaths}
                disabled={disabled}
                onChange={(successFlagPaths) => updateParse({ successFlagPaths })}
              />
              <CommaValuesField
                label={parseFieldLabel('successFlagValues', t)}
                value={probe.parse.successFlagValues}
                disabled={disabled}
                placeholder="true, 1"
                onChange={(successFlagValues) => updateParse({ successFlagValues })}
              />
              <PathsField
                label={parseFieldLabel('errorCodePaths', t)}
                value={probe.parse.errorCodePaths}
                disabled={disabled}
                onChange={(errorCodePaths) => updateParse({ errorCodePaths })}
              />
              <PathsField
                label={parseFieldLabel('errorMessagePaths', t)}
                value={probe.parse.errorMessagePaths}
                disabled={disabled}
                onChange={(errorMessagePaths) => updateParse({ errorMessagePaths })}
              />
              <PathsField
                label={parseFieldLabel('balancePaths', t)}
                value={probe.parse.balancePaths}
                disabled={disabled}
                onChange={(balancePaths) => updateParse({ balancePaths })}
              />
              <PathsField
                label={parseFieldLabel('quotaTotalPaths', t)}
                value={probe.parse.quotaTotalPaths}
                disabled={disabled}
                onChange={(quotaTotalPaths) => updateParse({ quotaTotalPaths })}
              />
              <PathsField
                label={parseFieldLabel('quotaUsedPaths', t)}
                value={probe.parse.quotaUsedPaths}
                disabled={disabled}
                onChange={(quotaUsedPaths) => updateParse({ quotaUsedPaths })}
              />
              <PathsField
                label={parseFieldLabel('dailyLimitPaths', t)}
                value={probe.parse.dailyLimitPaths}
                disabled={disabled}
                onChange={(dailyLimitPaths) => updateParse({ dailyLimitPaths })}
              />
              <PathsField
                label={parseFieldLabel('dailyUsedPaths', t)}
                value={probe.parse.dailyUsedPaths}
                disabled={disabled}
                onChange={(dailyUsedPaths) => updateParse({ dailyUsedPaths })}
              />
            </div>
          </section>
        </>
      ) : (
        <p className={styles.capabilityDisabledHint}>
          {t('plugins.tasks.captcha.probeDisabledHint')}
        </p>
      )}
    </section>
  );
};

interface TaskCfSolveModalProps {
  open: boolean;
  onClose: () => void;
  onSaved?: (settings: PluginTaskCaptchaSettings) => void;
}

/**
 * Global Cloudflare auto-solve configuration modal.
 *
 * The left pane holds the ordered priority list of solving services; the right
 * pane edits the selected service's basic fields plus per-capability request
 * templates and JSONPath parsing for Turnstile, full-page CF clearance and the
 * connection probe. The top bar keeps the global switch and outbound proxy.
 */
const TaskCfSolveModal: React.FC<TaskCfSolveModalProps> = ({ open, onClose, onSaved }) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(open);
  const availableProxyProfiles = React.useMemo(
    () => filterCaptchaProxyProfiles(proxyProfiles),
    [proxyProfiles],
  );

  const [enabled, setEnabled] = React.useState(false);
  const [proxySelection, setProxySelection] = React.useState<ProxySelection>({ mode: 'inherit' });
  const [services, setServices] = React.useState<CaptchaServiceDraft[]>([]);
  const [persistedIds, setPersistedIds] = React.useState<ReadonlySet<string>>(new Set());
  const [selectedServiceId, setSelectedServiceId] = React.useState<string | null>(null);
  const [activeTab, setActiveTab] = React.useState<CapabilityTab>('turnstile');
  const [protocolExpanded, setProtocolExpanded] = React.useState(false);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);
  const [testingById, setTestingById] = React.useState<Record<string, boolean>>({});
  const [testResults, setTestResults] = React.useState<Record<string, PluginTaskCaptchaTestResult>>({});

  const sessionRef = React.useRef(0);
  const loadSeqRef = React.useRef(0);
  const draftSeqRef = React.useRef(0);

  const serviceFeedbackKeys = React.useMemo(() => {
    const map = new Map<string, string>();
    for (const service of services) {
      map.set(service.id, buildServiceDraftFeedbackKey(service));
    }
    return map;
  }, [services]);
  const currentServiceFeedbackKeysRef = React.useRef(serviceFeedbackKeys);
  currentServiceFeedbackKeysRef.current = serviceFeedbackKeys;
  const previousServiceFeedbackKeysRef = React.useRef<Map<string, string>>(new Map());

  // Any service edit invalidates only that service's test feedback; removed
  // services also drop their result. Late responses are checked against the
  // same key in the test handler before they are applied.
  React.useEffect(() => {
    const previous = previousServiceFeedbackKeysRef.current;
    const changedIds = new Set<string>();
    for (const [id, key] of serviceFeedbackKeys) {
      if (previous.get(id) !== key) {
        changedIds.add(id);
      }
    }
    for (const previousId of previous.keys()) {
      if (!serviceFeedbackKeys.has(previousId)) {
        changedIds.add(previousId);
      }
    }
    previousServiceFeedbackKeysRef.current = new Map(serviceFeedbackKeys);
    if (changedIds.size === 0) return;
    setTestResults((current) => {
      let changed = false;
      const next = { ...current };
      for (const id of changedIds) {
        if (id in next) {
          delete next[id];
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [serviceFeedbackKeys]);

  const settingsFeedbackKey = React.useMemo(
    () => buildCaptchaSettingsFeedbackKey({ enabled, proxySelection, services }),
    [enabled, proxySelection, services],
  );
  const previousSettingsFeedbackKeyRef = React.useRef(settingsFeedbackKey);
  React.useEffect(() => {
    if (previousSettingsFeedbackKeyRef.current === settingsFeedbackKey) {
      return;
    }
    previousSettingsFeedbackKeyRef.current = settingsFeedbackKey;
    setSaveError(null);
  }, [settingsFeedbackKey]);

  // A changed outbound proxy can change every service's test outcome.
  const proxyFeedbackKey = `${proxySelection.mode}:${proxySelection.proxyId ?? ''}`;
  const previousProxyFeedbackKeyRef = React.useRef(proxyFeedbackKey);
  React.useEffect(() => {
    if (previousProxyFeedbackKeyRef.current === proxyFeedbackKey) {
      return;
    }
    previousProxyFeedbackKeyRef.current = proxyFeedbackKey;
    setTestResults({});
  }, [proxyFeedbackKey]);

  const resetDraft = React.useCallback(() => {
    setEnabled(false);
    setProxySelection({ mode: 'inherit' });
    setServices([]);
    setPersistedIds(new Set());
    setSelectedServiceId(null);
    setActiveTab('turnstile');
    setProtocolExpanded(false);
    setTestingById({});
    setTestResults({});
  }, []);

  const loadSettings = React.useCallback(async () => {
    const requestSeq = ++loadSeqRef.current;
    setLoading(true);
    setLoadError(null);
    try {
      const settings = await getPluginTaskCaptchaSettings();
      if (requestSeq !== loadSeqRef.current) {
        return;
      }
      const loadedServices = (settings.services ?? []).map(captchaServiceDraftFromView);
      setEnabled(Boolean(settings.enabled));
      setProxySelection(normalizeCaptchaProxySelection(settings.proxySelection));
      setServices(loadedServices);
      setPersistedIds(new Set(loadedServices.map((service) => service.id)));
      setSelectedServiceId(loadedServices[0]?.id ?? null);
      setActiveTab('turnstile');
      setProtocolExpanded(false);
      setTestingById({});
      setTestResults({});
      setSaveError(null);
    } catch (error) {
      if (requestSeq !== loadSeqRef.current) {
        return;
      }
      setLoadError(formatPluginError(error));
    } finally {
      if (requestSeq === loadSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  React.useEffect(() => {
    if (!open) {
      sessionRef.current += 1;
      loadSeqRef.current += 1;
      resetDraft();
      setLoading(false);
      setLoadError(null);
      setSaveError(null);
      return;
    }
    sessionRef.current += 1;
    setTestResults({});
    setTestingById({});
    setSaveError(null);
    void loadSettings();
  }, [loadSettings, open, resetDraft]);

  // Keep a valid selection whenever services are added, removed or reloaded.
  React.useEffect(() => {
    if (services.length === 0) {
      if (selectedServiceId !== null) {
        setSelectedServiceId(null);
      }
      return;
    }
    if (!selectedServiceId || !services.some((service) => service.id === selectedServiceId)) {
      setSelectedServiceId(services[0].id);
    }
  }, [selectedServiceId, services]);

  // Switching the selected service starts with the protocol section collapsed.
  React.useEffect(() => {
    setProtocolExpanded(false);
  }, [selectedServiceId]);

  const serviceIssuesById = React.useMemo(() => {
    const map = new Map<string, CaptchaServiceValidationIssue[]>();
    for (const service of services) {
      map.set(service.id, validateCaptchaServiceDraft(service));
    }
    return map;
  }, [services]);

  const selectedService = React.useMemo(
    () => services.find((service) => service.id === selectedServiceId) ?? null,
    [selectedServiceId, services],
  );
  const selectedIssues = selectedService
    ? serviceIssuesById.get(selectedService.id) ?? []
    : [];

  const proxySelectionPending = proxySelection.mode === 'profile' && proxyProfilesLoading;
  const proxyValidationMessage = !proxyProfilesLoading
    && !isCaptchaProxySelectionValid(proxySelection, availableProxyProfiles)
    ? t('plugins.tasks.captcha.proxyProfileRequired')
    : null;
  const missingEnabledService = isCaptchaEnabledWithoutService(enabled, services);

  const validationSummaryItems = React.useMemo(() => {
    const items: string[] = [];
    if (proxyValidationMessage) {
      items.push(proxyValidationMessage);
    }
    for (const service of services) {
      const issues = serviceIssuesById.get(service.id) ?? [];
      if (issues.length === 0) continue;
      const name = serviceDisplayName(service, t);
      for (const issue of issues) {
        items.push(`${name}: ${describeValidationIssue(issue, t)}`);
      }
    }
    return items;
  }, [proxyValidationMessage, serviceIssuesById, services, t]);

  const validateServiceForTest = (service: CaptchaServiceDraft): boolean =>
    (serviceIssuesById.get(service.id) ?? []).length === 0
    && !proxyValidationMessage
    && !proxySelectionPending;

  const buildSettingsPatch = (): PluginTaskCaptchaSettingsPatch => ({
    enabled,
    proxySelection: buildCaptchaProxyPatchSelection(proxySelection),
    services: services.map((service) => buildCaptchaServicePatch(
      service,
      persistedIds.has(service.id),
    )),
  });

  const buildTestPatch = (): PluginTaskCaptchaSettingsPatch => ({
    enabled,
    proxySelection: buildCaptchaProxyPatchSelection(proxySelection),
    services: services.map((service) => buildCaptchaServicePatch(service, true)),
  });

  const updateService = (
    id: string,
    updater: (service: CaptchaServiceDraft) => CaptchaServiceDraft,
  ) => {
    setServices((current) => current.map((service) => (
      service.id === id ? updater(service) : service
    )));
  };

  const patchService = (id: string, patch: Partial<CaptchaServiceDraft>) => {
    updateService(id, (service) => ({ ...service, ...patch }));
  };

  const generateDraftId = (current: readonly CaptchaServiceDraft[]): string => {
    let id = '';
    do {
      draftSeqRef.current += 1;
      id = `draft-${draftSeqRef.current}`;
    } while (current.some((service) => service.id === id));
    return id;
  };

  const handleAddService = (preset: PluginTaskCaptchaServicePreset) => {
    if (saving || loading || loadError || services.length >= MAX_CAPTCHA_SERVICES) {
      return;
    }
    const id = generateDraftId(services);
    const draft = preset === 'flaresolverr'
      ? createFlareSolverrCaptchaServiceDraft(
        id,
        t('plugins.tasks.captcha.presetNameFlareSolverr'),
      )
      : createCustomCaptchaServiceDraft(id, t('plugins.tasks.captcha.presetNameCustom'));
    setServices((current) => [...current, draft]);
    setSelectedServiceId(id);
    setActiveTab(preset === 'flaresolverr' ? 'cfClearance' : 'turnstile');
  };

  const handleRemoveService = (id: string) => {
    if (saving) return;
    const index = services.findIndex((service) => service.id === id);
    const next = services.filter((service) => service.id !== id);
    setServices(next);
    if (selectedServiceId === id) {
      const nextIndex = Math.min(Math.max(index, 0), next.length - 1);
      setSelectedServiceId(next.length > 0 ? next[nextIndex].id : null);
    }
    setPersistedIds((current) => {
      if (!current.has(id)) return current;
      const nextIds = new Set(current);
      nextIds.delete(id);
      return nextIds;
    });
    setTestResults((current) => {
      if (!(id in current)) return current;
      const nextResults = { ...current };
      delete nextResults[id];
      return nextResults;
    });
    setTestingById((current) => {
      if (!(id in current)) return current;
      const nextTesting = { ...current };
      delete nextTesting[id];
      return nextTesting;
    });
  };

  const handleMoveService = (index: number, direction: 'up' | 'down') => {
    if (saving) return;
    setServices((current) => moveCaptchaService(current, index, direction));
  };

  const handleTestService = async (service: CaptchaServiceDraft) => {
    if (saving || testingById[service.id] || loading || loadError) return;
    if (!validateServiceForTest(service)) return;
    const requestSession = sessionRef.current;
    const requestDraftKey = currentServiceFeedbackKeysRef.current.get(service.id)
      ?? buildServiceDraftFeedbackKey(service);
    const draftPatch = buildTestPatch();
    setTestingById((current) => ({ ...current, [service.id]: true }));
    try {
      const result = await testPluginTaskCaptchaSettings(service.id, draftPatch);
      if (requestSession !== sessionRef.current) return;
      if (currentServiceFeedbackKeysRef.current.get(service.id) !== requestDraftKey) return;
      setTestResults((current) => ({ ...current, [service.id]: result }));
    } catch (error) {
      if (requestSession !== sessionRef.current) return;
      if (currentServiceFeedbackKeysRef.current.get(service.id) !== requestDraftKey) return;
      setTestResults((current) => ({
        ...current,
        [service.id]: {
          ok: false,
          probeSkipped: false,
          serviceId: service.id,
          errorCode: null,
          message: formatPluginError(error),
          balance: null,
        },
      }));
    } finally {
      if (requestSession === sessionRef.current) {
        setTestingById((current) => {
          if (!(service.id in current)) return current;
          const nextTesting = { ...current };
          delete nextTesting[service.id];
          return nextTesting;
        });
      }
    }
  };

  const handleSave = async () => {
    if (saving || Object.values(testingById).some(Boolean)) return;
    if (
      loading
      || loadError
      || proxySelectionPending
      || missingEnabledService
      || validationSummaryItems.length > 0
    ) {
      return;
    }
    const requestSession = sessionRef.current;
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await savePluginTaskCaptchaSettings(buildSettingsPatch());
      message.success(t('plugins.tasks.captcha.saveSuccess'));
      onSaved?.(saved);
      onClose();
    } catch (error) {
      if (requestSession !== sessionRef.current) return;
      setSaveError(t('plugins.tasks.captcha.saveFailed', { error: formatPluginError(error) }));
    } finally {
      setSaving(false);
    }
  };

  const renderTestResult = (result: PluginTaskCaptchaTestResult) => {
    if (result.probeSkipped) {
      return <InlineNotice type="info" title={t('plugins.tasks.captcha.probeSkipped')} />;
    }
    if (!result.ok) {
      const mappedTitle = result.errorCode ? captchaErrorTitle(result.errorCode, t) : null;
      const messageText = (result.message ?? '').trim();
      const title = mappedTitle ?? (messageText || t('plugins.tasks.captcha.testFailed'));
      const description = mappedTitle && messageText && messageText !== mappedTitle
        ? messageText
        : undefined;
      return <InlineNotice type="error" title={title} description={description} />;
    }
    const parts: string[] = [];
    const balance = result.balance;
    if (balance) {
      if (balance.balance !== null && balance.balance !== undefined) {
        parts.push(t('plugins.tasks.captcha.balance', { balance: String(balance.balance) }));
      }
      if (
        balance.quotaTotal !== null && balance.quotaTotal !== undefined
        && balance.quotaUsed !== null && balance.quotaUsed !== undefined
      ) {
        parts.push(t('plugins.tasks.captcha.quotaUsage', {
          used: String(balance.quotaUsed),
          total: String(balance.quotaTotal),
        }));
      }
      if (
        balance.dailyLimit !== null && balance.dailyLimit !== undefined
        && balance.dailyUsed !== null && balance.dailyUsed !== undefined
      ) {
        parts.push(t('plugins.tasks.captcha.dailyUsage', {
          used: String(balance.dailyUsed),
          limit: String(balance.dailyLimit),
        }));
      }
    }
    return (
      <InlineNotice
        type="success"
        title={t('plugins.tasks.captcha.testSuccess')}
        description={parts.length > 0 ? parts.join(' · ') : undefined}
      />
    );
  };

  const anyTesting = Object.values(testingById).some(Boolean);
  const atServiceLimit = services.length >= MAX_CAPTCHA_SERVICES;
  const addDisabled = loading || Boolean(loadError) || saving || atServiceLimit;
  const blocked = loading
    || Boolean(loadError)
    || proxySelectionPending
    || missingEnabledService
    || validationSummaryItems.length > 0;

  const addServiceMenuItems = React.useMemo(
    () => [
      { key: 'flaresolverr', label: t('plugins.tasks.captcha.presetNameFlareSolverr') },
      { key: 'custom', label: t('plugins.tasks.captcha.presetNameCustom') },
    ],
    [t],
  );

  const capabilityTabOptions = React.useMemo(
    () => [
      { value: 'turnstile' as const, label: t('plugins.tasks.captcha.tabTurnstile') },
      { value: 'cfClearance' as const, label: t('plugins.tasks.captcha.tabCfClearance') },
      { value: 'probe' as const, label: t('plugins.tasks.captcha.tabProbe') },
    ],
    [t],
  );

  const footer = (
    <div className={styles.footer}>
      {validationSummaryItems.length > 0 ? (
        <InlineNotice
          type="error"
          title={t('plugins.tasks.captcha.validationSummaryTitle')}
          description={(
            <ul className={styles.validationList}>
              {validationSummaryItems.map((item, index) => (
                <li key={`${index}-${item}`}>{item}</li>
              ))}
            </ul>
          )}
          className={styles.footerNotice}
        />
      ) : null}
      <div className={styles.footerActions}>
        <AppButton
          size="lg"
          variant="default"
          icon={<X size={14} aria-hidden="true" />}
          disabled={saving}
          onClick={onClose}
        >
          {t('plugins.tasks.captcha.cancel')}
        </AppButton>
        <AppButton
          size="lg"
          variant="primary"
          icon={<Save size={14} aria-hidden="true" />}
          loading={saving}
          disabled={saving || anyTesting || blocked}
          onClick={() => void handleSave()}
        >
          {saving ? t('plugins.tasks.captcha.saving') : t('plugins.tasks.captcha.save')}
        </AppButton>
      </div>
    </div>
  );

  const renderGlobalSection = () => (
    <section className={styles.globalCard}>
      <div className={combineClassNames(styles.globalFieldRow, styles.globalToggleRow)}>
        <span className={combineClassNames(styles.rowLabel, styles.globalToggleLabel)}>
          {t('plugins.tasks.captcha.enabled')}
        </span>
        <div className={styles.rowControl}>
          <div className={styles.toggleLine}>
            <AppSwitch
              size="md"
              checked={enabled}
              disabled={saving}
              ariaLabel={t('plugins.tasks.captcha.enabled')}
              onChange={setEnabled}
            />
            <span className={styles.fieldHelper}>
              {t('plugins.tasks.captcha.enabledHint')}
            </span>
          </div>
        </div>
      </div>
      <div className={styles.globalFieldRow}>
        <span className={combineClassNames(styles.rowLabel, styles.globalProxyLabel)}>
          {t('plugins.tasks.captcha.proxy')}
        </span>
        <div className={styles.rowControl}>
          <ChannelProxySelect
            context="task-captcha"
            value={proxySelection}
            onChange={setProxySelection}
            disabled={saving}
            profiles={proxyProfiles}
            profilesLoading={proxyProfilesLoading}
            profilesLoadFailed={proxyProfilesLoadFailed}
            allowedModes={CAPTCHA_PROXY_MODES}
            allowedProtocols={CAPTCHA_PROXY_PROTOCOLS}
          />
          <span className={styles.fieldHelper}>{t('plugins.tasks.captcha.proxyHint')}</span>
        </div>
      </div>
      {missingEnabledService ? (
        <InlineNotice type="warning" title={t('plugins.tasks.captcha.noEnabledService')} />
      ) : null}
    </section>
  );

  const renderServiceList = () => (
    <aside className={styles.servicePane} aria-label={t('plugins.tasks.captcha.serviceListTitle', { count: services.length })}>
      <div className={styles.paneHeader}>
        <h3 className={styles.paneTitle}>
          {t('plugins.tasks.captcha.serviceListTitle', { count: services.length })}
        </h3>
        <Dropdown
          trigger={['click']}
          disabled={addDisabled}
          menu={{
            items: addServiceMenuItems,
            onClick: ({ key }) => handleAddService(key as PluginTaskCaptchaServicePreset),
          }}
        >
          <AppButton
            size="sm"
            variant="default"
            icon={<Plus size={13} aria-hidden="true" />}
            disabled={addDisabled}
            title={atServiceLimit
              ? t('plugins.tasks.captcha.serviceLimitReached', { max: MAX_CAPTCHA_SERVICES })
              : undefined}
          >
            {t('plugins.tasks.captcha.addService')}
          </AppButton>
        </Dropdown>
      </div>

      {services.length === 0 ? (
        <div className={styles.serviceEmpty}>
          <div className={styles.serviceEmptyTitle}>
            {t('plugins.tasks.captcha.serviceListEmptyTitle')}
          </div>
          <p className={styles.serviceEmptyDescription}>
            {t('plugins.tasks.captcha.serviceListEmptyDescription')}
          </p>
          <div className={styles.serviceEmptyActions}>
            <AppButton
              size="sm"
              variant="primary"
              icon={<Plus size={13} aria-hidden="true" />}
              disabled={addDisabled}
              onClick={() => handleAddService('flaresolverr')}
            >
              {t('plugins.tasks.captcha.addPresetFlareSolverr')}
            </AppButton>
            <AppButton
              size="sm"
              variant="default"
              icon={<Plus size={13} aria-hidden="true" />}
              disabled={addDisabled}
              onClick={() => handleAddService('custom')}
            >
              {t('plugins.tasks.captcha.addCustomService')}
            </AppButton>
          </div>
        </div>
      ) : (
        <div className={styles.serviceList}>
          {services.map((service, index) => {
            const issues = serviceIssuesById.get(service.id) ?? [];
            const isSelected = service.id === selectedServiceId;
            const hostSummary = summarizeServiceHost(service.baseUrl);
            return (
              <div
                key={service.id}
                role="button"
                tabIndex={0}
                className={combineClassNames(
                  styles.serviceItem,
                  isSelected && styles.serviceItemActive,
                  issues.length > 0 && styles.serviceItemInvalid,
                )}
                aria-pressed={isSelected}
                onClick={() => setSelectedServiceId(service.id)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    setSelectedServiceId(service.id);
                  }
                }}
              >
                <div className={styles.serviceItemTop}>
                  <span className={styles.serviceRank}>#{index + 1}</span>
                  <span className={styles.serviceName} title={serviceDisplayName(service, t)}>
                    {serviceDisplayName(service, t)}
                  </span>
                  <span className={styles.presetBadge}>
                    {presetBadgeLabel(service.preset, t)}
                  </span>
                  {issues.length > 0 ? (
                    <span
                      className={styles.serviceWarning}
                      title={t('plugins.tasks.captcha.serviceInvalidHint')}
                    >
                      <TriangleAlert size={13} aria-hidden="true" />
                    </span>
                  ) : null}
                </div>
                <span className={styles.serviceHost} title={service.baseUrl.trim() || undefined}>
                  {hostSummary ?? t('plugins.tasks.captcha.serviceHostUnset')}
                </span>
                <div className={styles.serviceItemFooter}>
                  <span
                    className={styles.serviceEnabledToggle}
                    onClick={(event) => event.stopPropagation()}
                  >
                    <AppSwitch
                      size="sm"
                      checked={service.enabled}
                      disabled={saving}
                      ariaLabel={`${t('plugins.tasks.captcha.enabled')}: ${serviceDisplayName(service, t)}`}
                      onChange={(checked) => patchService(service.id, { enabled: checked })}
                    />
                    <span className={styles.serviceEnabledLabel}>
                      {t('plugins.tasks.captcha.serviceEnabledShort')}
                    </span>
                  </span>
                  <span
                    className={styles.serviceItemActions}
                    onClick={(event) => event.stopPropagation()}
                    onKeyDown={(event) => event.stopPropagation()}
                  >
                    <AppIconButton
                      size="sm"
                      icon={<ArrowUp size={13} aria-hidden="true" />}
                      title={t('plugins.tasks.captcha.moveUp')}
                      disabled={saving || index === 0}
                      onClick={() => handleMoveService(index, 'up')}
                    />
                    <AppIconButton
                      size="sm"
                      icon={<ArrowDown size={13} aria-hidden="true" />}
                      title={t('plugins.tasks.captcha.moveDown')}
                      disabled={saving || index === services.length - 1}
                      onClick={() => handleMoveService(index, 'down')}
                    />
                    <AppIconButton
                      size="sm"
                      danger
                      icon={<Trash2 size={13} aria-hidden="true" />}
                      title={t('plugins.tasks.captcha.deleteService')}
                      disabled={saving}
                      onClick={() => handleRemoveService(service.id)}
                    />
                  </span>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </aside>
  );

  const renderServiceEditor = () => {
    if (!selectedService) {
      return (
        <section className={styles.editorPane}>
          <div className={styles.editorEmpty}>
            {t('plugins.tasks.captcha.noServiceSelected')}
          </div>
        </section>
      );
    }
    const service = selectedService;
    const issues = selectedIssues;
    const isTesting = Boolean(testingById[service.id]);
    const testResult = testResults[service.id] ?? null;
    const testDisabled = saving
      || isTesting
      || loading
      || Boolean(loadError)
      || issues.length > 0
      || proxySelectionPending
      || Boolean(proxyValidationMessage);
    const protocolSummaryLabels: string[] = [];
    if (service.turnstile.enabled) {
      protocolSummaryLabels.push(t('plugins.tasks.captcha.tabTurnstile'));
    }
    if (service.cfClearance.enabled) {
      protocolSummaryLabels.push(t('plugins.tasks.captcha.protocolSummaryCfClearance'));
    }
    if (service.probe.enabled) {
      protocolSummaryLabels.push(t('plugins.tasks.captcha.tabProbe'));
    }
    const hasProtocolIssues = issues.some(isProtocolValidationIssue);

    return (
      <section className={styles.editorPane} aria-label={serviceDisplayName(service, t)}>
        <header className={styles.editorHeader}>
          <div className={styles.editorTitleGroup}>
            <h3 className={styles.editorTitle}>{serviceDisplayName(service, t)}</h3>
            <span className={styles.presetBadge}>
              {presetBadgeLabel(service.preset, t)}
            </span>
            {!service.enabled ? (
              <span className={styles.disabledBadge}>
                {t('plugins.tasks.captcha.serviceDisabledBadge')}
              </span>
            ) : null}
          </div>
          <AppButton
            size="sm"
            variant="default"
            icon={<Zap size={13} aria-hidden="true" />}
            loading={isTesting}
            disabled={testDisabled}
            onClick={() => void handleTestService(service)}
          >
            {isTesting
              ? t('plugins.tasks.captcha.testing')
              : t('plugins.tasks.captcha.test')}
          </AppButton>
        </header>

        {testResult ? (
          <div className={styles.testResult}>{renderTestResult(testResult)}</div>
        ) : null}

        {issues.length > 0 ? (
          <InlineNotice
            type="warning"
            title={t('plugins.tasks.captcha.serviceIssuesTitle')}
            description={(
              <ul className={styles.issueList}>
                {issues.map((issue, index) => (
                  <li key={`${issue.code}-${issue.capability ?? ''}-${issue.field ?? ''}-${issue.variable ?? ''}-${index}`}>
                    {describeValidationIssue(issue, t)}
                  </li>
                ))}
              </ul>
            )}
          />
        ) : null}

        <section className={styles.editorSection}>
          <h4 className={styles.sectionHeading}>{t('plugins.tasks.captcha.basicSection')}</h4>
          <div className={styles.fieldRow}>
            <label className={styles.rowLabel} htmlFor={`captcha-service-name-${service.id}`}>
              {t('plugins.tasks.captcha.serviceName')}
            </label>
            <div className={styles.rowControl}>
              <Input
                id={`captcha-service-name-${service.id}`}
                size="small"
                value={service.name}
                disabled={saving}
                placeholder={t('plugins.tasks.captcha.serviceNamePlaceholder')}
                onChange={(event) => patchService(service.id, { name: event.target.value })}
              />
            </div>
          </div>
          <div className={styles.fieldRow}>
            <label className={styles.rowLabel} htmlFor={`captcha-service-base-url-${service.id}`}>
              {t('plugins.tasks.captcha.baseUrl')}
            </label>
            <div className={styles.rowControl}>
              <Input
                id={`captcha-service-base-url-${service.id}`}
                size="small"
                className={styles.monoInput}
                value={service.baseUrl}
                disabled={saving}
                placeholder={t('plugins.tasks.captcha.baseUrlPlaceholder')}
                onChange={(event) => patchService(service.id, { baseUrl: event.target.value })}
              />
              <span className={styles.fieldHelper}>
                {t('plugins.tasks.captcha.baseUrlHint')}
              </span>
            </div>
          </div>
          <div className={styles.fieldRow}>
            <label className={styles.rowLabel} htmlFor={`captcha-service-api-key-${service.id}`}>
              {t('plugins.tasks.captcha.apiKey')}
            </label>
            <div className={styles.rowControl}>
              <Input.Password
                id={`captcha-service-api-key-${service.id}`}
                size="small"
                value={service.apiKey}
                disabled={saving}
                placeholder={service.hasApiKey && !service.clearApiKey
                  ? t('plugins.tasks.captcha.apiKeySavedPlaceholder')
                  : t('plugins.tasks.captcha.apiKeyPlaceholder')}
                onChange={(event) => {
                  const nextKey = event.target.value;
                  updateService(service.id, (current) => ({
                    ...current,
                    apiKey: nextKey,
                    clearApiKey: nextKey ? false : current.clearApiKey,
                  }));
                }}
              />
              {service.hasApiKey || service.clearApiKey ? (
                <div className={styles.secretRow}>
                  <AppButton
                    size="sm"
                    variant="ghost"
                    disabled={saving}
                    onClick={() => patchService(service.id, { clearApiKey: !service.clearApiKey })}
                  >
                    {service.clearApiKey
                      ? t('plugins.tasks.captcha.undoClearSecret')
                      : t('plugins.tasks.captcha.clearSecret')}
                  </AppButton>
                  {service.clearApiKey ? (
                    <span className={styles.secretClearedHint}>
                      {t('plugins.tasks.captcha.secretClearedHint')}
                    </span>
                  ) : null}
                </div>
              ) : null}
              <span className={styles.fieldHelper}>
                {t('plugins.tasks.captcha.apiKeyHint')}
              </span>
            </div>
          </div>
          <div className={styles.fieldRow}>
            <label className={styles.rowLabel} htmlFor={`captcha-service-timeout-${service.id}`}>
              {t('plugins.tasks.captcha.timeout')}
            </label>
            <div className={styles.rowControl}>
              <div className={styles.numberInputWithHint}>
                <InputNumber
                  id={`captcha-service-timeout-${service.id}`}
                  size="small"
                  className={styles.numberInput}
                  min={MIN_CAPTCHA_TIMEOUT_SECS}
                  max={MAX_CAPTCHA_TIMEOUT_SECS}
                  precision={0}
                  disabled={saving}
                  value={service.timeoutSecs}
                  suffix={t('plugins.tasks.captcha.timeoutUnit')}
                  onChange={(value) => patchService(service.id, {
                    timeoutSecs: typeof value === 'number' ? value : DEFAULT_CAPTCHA_TIMEOUT_SECS,
                  })}
                />
                <span className={styles.fieldHelper}>
                  {t('plugins.tasks.captcha.timeoutHint')}
                </span>
              </div>
            </div>
          </div>
        </section>

        <section className={styles.editorSection}>
          <button
            type="button"
            className={styles.protocolToggle}
            aria-expanded={protocolExpanded}
            onClick={() => setProtocolExpanded((current) => !current)}
          >
            <span className={styles.protocolToggleTitle}>
              {protocolExpanded
                ? <ChevronDown size={15} aria-hidden="true" />
                : <ChevronRight size={15} aria-hidden="true" />}
              <span className={styles.sectionHeading}>
                {t('plugins.tasks.captcha.protocolSection')}
              </span>
            </span>
            <span className={styles.protocolToggleMeta}>
              {protocolSummaryLabels.length > 0 ? (
                <span className={styles.protocolTags}>
                  {protocolSummaryLabels.map((label) => (
                    <span key={label} className={styles.protocolTag}>{label}</span>
                  ))}
                </span>
              ) : null}
              {hasProtocolIssues ? (
                <span
                  className={styles.protocolWarning}
                  title={t('plugins.tasks.captcha.serviceInvalidHint')}
                >
                  <TriangleAlert size={13} aria-hidden="true" />
                </span>
              ) : null}
              <span className={styles.protocolToggleHint}>
                {protocolExpanded
                  ? t('plugins.tasks.captcha.collapse')
                  : t('plugins.tasks.captcha.expand')}
              </span>
            </span>
          </button>

          {protocolExpanded ? (
            <div className={styles.protocolBody}>
              <SegmentedTabs<CapabilityTab>
                className={styles.protocolTabs}
                value={activeTab}
                options={capabilityTabOptions}
                ariaLabel={t('plugins.tasks.captcha.protocolTabsAria')}
                role="tablist"
                onChange={setActiveTab}
              />

              <div className={styles.variableHint}>
                <span className={styles.variableHintLabel}>
                  {t('plugins.tasks.captcha.variablesLabel')}
                </span>
                <div className={styles.variableChips}>
                  {CAPTCHA_ALLOWED_VARIABLES.map((variable) => (
                    <code key={variable} className={styles.variableChip}>
                      {`{{${variable}}}`}
                    </code>
                  ))}
                </div>
                <span className={styles.fieldHelper}>
                  {t('plugins.tasks.captcha.splitProxyHint')}
                </span>
              </div>

              {activeTab === 'turnstile' ? (
                <ActionCapabilityPanel
                  key={`${service.id}-turnstile`}
                  capability="turnstile"
                  action={service.turnstile}
                  disabled={saving}
                  onChange={(turnstile) => patchService(service.id, { turnstile })}
                />
              ) : null}
              {activeTab === 'cfClearance' ? (
                <ActionCapabilityPanel
                  key={`${service.id}-cfClearance`}
                  capability="cfClearance"
                  action={service.cfClearance}
                  disabled={saving}
                  onChange={(cfClearance) => patchService(service.id, { cfClearance })}
                />
              ) : null}
              {activeTab === 'probe' ? (
                <ProbeCapabilityPanel
                  key={`${service.id}-probe`}
                  probe={service.probe}
                  disabled={saving}
                  onChange={(probe) => patchService(service.id, { probe })}
                />
              ) : null}
            </div>
          ) : null}
        </section>
      </section>
    );
  };

  return (
    <Modal
      open={open}
      centered
      width={WIDE_WORKBENCH_MODAL_WIDTH}
      onCancel={() => {
        if (!saving) onClose();
      }}
      rootClassName={styles.modalRoot}
      title={t('plugins.tasks.captcha.title')}
      closable={!saving}
      keyboard={!saving}
      mask={{ closable: !saving }}
      footer={footer}
    >
      <div className={styles.content}>
        {loading ? (
          <InlineNotice type="info" title={t('plugins.tasks.captcha.loading')} />
        ) : null}
        {loadError ? (
          <InlineNotice
            type="error"
            title={t('plugins.tasks.captcha.loadFailed', { error: loadError })}
            action={(
              <AppButton
                size="sm"
                variant="subtle"
                onClick={() => void loadSettings()}
              >
                {t('plugins.tasks.captcha.retry')}
              </AppButton>
            )}
          />
        ) : null}
        {saveError ? <InlineNotice type="error" title={saveError} /> : null}
        {!loading && !loadError ? (
          <>
            {renderGlobalSection()}
            <div className={styles.layout}>
              {renderServiceList()}
              {renderServiceEditor()}
            </div>
          </>
        ) : null}
      </div>
    </Modal>
  );
};

export default TaskCfSolveModal;
