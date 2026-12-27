import React from 'react';
import {
  App,
  Checkbox,
  Input,
  InputNumber,
  Modal,
  Select,
  Switch,
  Tooltip,
} from '@/ui';
import {
  ArrowDown,
  ArrowUp,
  FileCode2,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Settings2,
  Trash2,
  Wand2,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice, { type InlineNoticeType } from '@/components/common/InlineNotice';
import PlainTextEditor from '@/components/common/PlainTextEditor';
import { SegmentedTabs, type SegmentedTabsOption } from '@/components/common/SegmentedTabs';
import {
  parseTaskScript,
  previewTaskScript,
  savePluginTask,
  saveTaskScript,
  type PluginTaskActionDef,
  type PluginTaskFieldDef,
  type PluginTaskOutcome,
  type PluginTaskSchedule,
  type PluginTaskScript,
  type PluginTaskStatusFieldDef,
  type PluginTaskView,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  TASK_CRON_PRESETS,
  defaultValuesForFields,
  formatTaskDuration,
  nonSecretTaskValues,
  taskHasSecretFields,
  taskStatusLabel,
  taskTimezoneOptions,
  type TaskCronPresetId,
} from '../utils/taskHelpers';
import {
  BLANK_TASK_SCRIPT_BODY,
  createBlankTaskScript,
  createLoginCheckinTemplate,
  createWebWatchTemplate,
  parseScriptDomainsInput,
  serializeTaskScriptHeader,
} from '../utils/taskScriptTemplates';
import TaskDeclarativeForm from './TaskDeclarativeForm';
import styles from './TaskScriptEditorModal.module.less';

interface TaskScriptEditorModalProps {
  open: boolean;
  /** Existing script to edit; `null` starts a new unsaved script. */
  script: PluginTaskScript | null;
  /** Task instances that reference this script; used to reuse real params and secrets in preview. */
  relatedTasks?: PluginTaskView[];
  /** Close the editor and open the task configuration drawer for this instance. */
  onOpenTaskConfig?: (task: PluginTaskView) => void;
  onClose: () => void;
  onSaved: (saved: PluginTaskScript, createdTask: PluginTaskView | null) => void;
}

type EditorTab = 'ui' | 'basic' | 'code';
type CodeNotice = { type: InlineNoticeType; title: string };

const SCHEDULE_SENTINEL = '__schedule__';
const NO_SOURCE_TASK = '__form_defaults__';
const DEFAULT_SCHEDULE: PluginTaskSchedule = { kind: 'cron', expr: '0 9 * * *' };
const OPTION_FIELD_TYPES = new Set(['select', 'segmented', 'multiselect']);
const EMPTY_SAVED_SECRETS: Record<string, boolean> = {};
const EMPTY_CLEAR_SECRETS: string[] = [];

const cloneScript = (script: PluginTaskScript): PluginTaskScript => ({
  ...script,
  defaultSchedule: script.defaultSchedule ? { ...script.defaultSchedule } : undefined,
  domains: [...(script.domains ?? [])],
  fields: (script.fields ?? []).map((field) => ({
    ...field,
    options: (field.options ?? []).map((option) => ({ ...option })),
    when: field.when ? { ...field.when } : null,
  })),
  actions: (script.actions ?? []).map((action) => ({ ...action })),
  statusFields: (script.statusFields ?? []).map((status) => ({ ...status })),
});

const moveItem = <T,>(items: T[], index: number, delta: -1 | 1): T[] => {
  const target = index + delta;
  if (target < 0 || target >= items.length) return items;
  const next = [...items];
  const [picked] = next.splice(index, 1);
  next.splice(target, 0, picked);
  return next;
};

const nextGeneratedKey = (prefix: string, used: Set<string>): string => {
  let index = used.size + 1;
  while (used.has(`${prefix}_${index}`)) index += 1;
  return `${prefix}_${index}`;
};

const isOptionFieldType = (type: string): boolean => OPTION_FIELD_TYPES.has(type);

/**
 * Stage-5 single-file task script editor: visual form builder, metadata and
 * permissions, Monaco code view with two-way sync, and a live sandbox preview.
 */
const TaskScriptEditorModal: React.FC<TaskScriptEditorModalProps> = ({
  open,
  script,
  relatedTasks = [],
  onOpenTaskConfig,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();
  const isNew = script === null;

  const [draft, setDraft] = React.useState<PluginTaskScript>(() => createBlankTaskScript());
  const [tab, setTab] = React.useState<EditorTab>('ui');
  const [codeText, setCodeText] = React.useState('');
  const [codeDirty, setCodeDirty] = React.useState(false);
  const [codeNotice, setCodeNotice] = React.useState<CodeNotice | null>(null);
  const [syncing, setSyncing] = React.useState(false);
  const [newDomain, setNewDomain] = React.useState('');
  const [createTask, setCreateTask] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);

  const [previewValues, setPreviewValues] = React.useState<Record<string, unknown>>({});
  const [previewStorage, setPreviewStorage] = React.useState<Record<string, string>>({});
  const [previewStatus, setPreviewStatus] = React.useState<Record<string, string>>({});
  const [previewOutcome, setPreviewOutcome] = React.useState<PluginTaskOutcome | null>(null);
  const [previewBusyId, setPreviewBusyId] = React.useState<string | null>(null);
  const [previewLogs, setPreviewLogs] = React.useState('');
  const [previewSourceTaskId, setPreviewSourceTaskId] = React.useState<string | null>(null);

  const selectedSourceTask = previewSourceTaskId
    ? relatedTasks.find((task) => task.id === previewSourceTaskId) ?? null
    : null;

  React.useEffect(() => {
    if (!open) return;
    const seed = script ? cloneScript(script) : createBlankTaskScript();
    setDraft(seed);
    setCodeText(serializeTaskScriptHeader(seed));
    setCodeDirty(false);
    setCodeNotice(null);
    setSyncing(false);
    setTab('ui');
    setNewDomain('');
    setCreateTask(false);
    setSaving(false);
    setSaveError(null);
    setPreviewValues(defaultValuesForFields(seed.fields ?? []));
    setPreviewStorage({});
    setPreviewStatus({});
    setPreviewOutcome(null);
    setPreviewBusyId(null);
    setPreviewLogs('');
    setPreviewSourceTaskId(null);
  }, [open, script]);

  const applyDraft = React.useCallback((next: PluginTaskScript) => {
    setDraft(next);
    setCodeText(serializeTaskScriptHeader(next));
    setCodeDirty(false);
    setCodeNotice(null);
    setSaveError(null);
  }, []);

  const updateDraft = (patch: Partial<PluginTaskScript>) => {
    applyDraft({ ...draft, ...patch });
  };

  const updateCronSchedule = (patch: { expr?: string; timezone?: string | null }) => {
    const base: Extract<PluginTaskSchedule, { kind: 'cron' }> = draft.defaultSchedule?.kind === 'cron'
      ? draft.defaultSchedule
      : DEFAULT_SCHEDULE as Extract<PluginTaskSchedule, { kind: 'cron' }>;
    const nextExpr = patch.expr ?? base.expr;
    const nextTimezone = patch.timezone !== undefined
      ? (patch.timezone ?? '').trim()
      : (base.timezone ?? '').trim();
    const nextSchedule: PluginTaskSchedule = nextTimezone
      ? { kind: 'cron', expr: nextExpr, timezone: nextTimezone }
      : { kind: 'cron', expr: nextExpr };
    updateDraft({ defaultSchedule: nextSchedule });
  };

  const cronPresetLabel = (presetId: TaskCronPresetId): string => {
    switch (presetId) {
      case 'dailyNine':
        return t('plugins.tasks.presets.dailyNine');
      case 'dailyFiveAfterMidnight':
        return t('plugins.tasks.presets.dailyFiveAfterMidnight');
      case 'hourly':
        return t('plugins.tasks.presets.hourly');
      case 'everyThirtyMinutes':
        return t('plugins.tasks.presets.everyThirtyMinutes');
      default:
        return t('plugins.tasks.presets.mondayNine');
    }
  };

  // ---- visual form ---------------------------------------------------------

  const updateField = (index: number, patch: Partial<PluginTaskFieldDef>) => {
    applyDraft({
      ...draft,
      fields: (draft.fields ?? []).map((field, fieldIndex) => (
        fieldIndex === index ? { ...field, ...patch } : field
      )),
    });
  };

  const updateFieldKey = (index: number, key: string) => {
    const previousKey = (draft.fields ?? [])[index]?.key;
    applyDraft({
      ...draft,
      fields: (draft.fields ?? []).map((field, fieldIndex) => {
        if (fieldIndex === index) return { ...field, key };
        if (previousKey && field.when?.key === previousKey) {
          return { ...field, when: { ...field.when, key } };
        }
        return field;
      }),
      actions: (draft.actions ?? []).map((action) => (
        previousKey && action.attachToField === previousKey
          ? { ...action, attachToField: key }
          : action
      )),
    });
  };

  const updateFieldType = (index: number, type: string) => {
    applyDraft({
      ...draft,
      fields: (draft.fields ?? []).map((field, fieldIndex) => {
        if (fieldIndex !== index) return field;
        const next: PluginTaskFieldDef = { ...field, type };
        if (type === 'password') next.secret = true;
        if (isOptionFieldType(type) && (next.options ?? []).length === 0) {
          next.options = [
            {
              value: 'option1',
              label: t('plugins.tasks.editor.fields.defaultOptionLabel', { index: 1 }),
            },
            {
              value: 'option2',
              label: t('plugins.tasks.editor.fields.defaultOptionLabel', { index: 2 }),
            },
          ];
        }
        return next;
      }),
    });
  };

  const addField = () => {
    const fields = draft.fields ?? [];
    const key = nextGeneratedKey('field', new Set(fields.map((field) => field.key)));
    updateDraft({
      fields: [
        ...fields,
        {
          key,
          label: t('plugins.tasks.editor.fields.defaultLabel', { index: fields.length + 1 }),
          type: 'text',
          group: 'basic',
        },
      ],
    });
  };

  const removeField = (index: number) => {
    const removed = (draft.fields ?? [])[index];
    if (!removed) return;
    applyDraft({
      ...draft,
      fields: (draft.fields ?? [])
        .filter((_, fieldIndex) => fieldIndex !== index)
        .map((field) => (field.when?.key === removed.key ? { ...field, when: null } : field)),
      actions: (draft.actions ?? []).map((action) => (
        action.attachToField === removed.key
          ? { ...action, placement: 'footer', attachToField: null }
          : action
      )),
    });
  };

  const moveField = (index: number, delta: -1 | 1) => {
    updateDraft({ fields: moveItem(draft.fields ?? [], index, delta) });
  };

  const updateFieldOption = (
    fieldIndex: number,
    optionIndex: number,
    patch: { value?: string; label?: string },
  ) => {
    const field = (draft.fields ?? [])[fieldIndex];
    if (!field) return;
    const options = (field.options ?? []).map((option, index) => (
      index === optionIndex ? { ...option, ...patch } : option
    ));
    updateField(fieldIndex, { options });
  };

  const addFieldOption = (fieldIndex: number) => {
    const field = (draft.fields ?? [])[fieldIndex];
    if (!field) return;
    const options = field.options ?? [];
    const used = new Set(options.map((option) => option.value));
    let index = options.length + 1;
    while (used.has(`option${index}`)) index += 1;
    updateField(fieldIndex, {
      options: [
        ...options,
        {
          value: `option${index}`,
          label: t('plugins.tasks.editor.fields.defaultOptionLabel', { index }),
        },
      ],
    });
  };

  const removeFieldOption = (fieldIndex: number, optionIndex: number) => {
    const field = (draft.fields ?? [])[fieldIndex];
    if (!field) return;
    updateField(fieldIndex, {
      options: (field.options ?? []).filter((_, index) => index !== optionIndex),
    });
  };

  const updateConditionKey = (fieldIndex: number, key?: string) => {
    if (!key) {
      updateField(fieldIndex, { when: null });
      return;
    }
    const target = (draft.fields ?? []).find((field) => field.key === key);
    updateField(fieldIndex, {
      when: { key, equals: target?.options?.[0]?.value ?? '' },
    });
  };

  const updateConditionEquals = (fieldIndex: number, equals: string) => {
    const field = (draft.fields ?? [])[fieldIndex];
    if (!field?.when) return;
    updateField(fieldIndex, { when: { ...field.when, equals } });
  };

  const updateAction = (index: number, patch: Partial<PluginTaskActionDef>) => {
    applyDraft({
      ...draft,
      actions: (draft.actions ?? []).map((action, actionIndex) => (
        actionIndex === index ? { ...action, ...patch } : action
      )),
    });
  };

  const addAction = () => {
    const actions = draft.actions ?? [];
    const id = nextGeneratedKey('action', new Set(actions.map((action) => action.id)));
    updateDraft({
      actions: [
        ...actions,
        {
          id,
          label: t('plugins.tasks.editor.actions.defaultLabel', { index: actions.length + 1 }),
          variant: 'outline',
          placement: 'footer',
        },
      ],
    });
  };

  const moveAction = (index: number, delta: -1 | 1) => {
    updateDraft({ actions: moveItem(draft.actions ?? [], index, delta) });
  };

  const updateActionPlacement = (index: number, placement: string) => {
    const firstFieldKey = (draft.fields ?? [])[0]?.key ?? null;
    updateAction(index, {
      placement,
      attachToField: placement === 'inline' ? firstFieldKey : null,
    });
  };

  const addStatusField = () => {
    const statusFields = draft.statusFields ?? [];
    const key = nextGeneratedKey('status', new Set(statusFields.map((status) => status.key)));
    updateDraft({
      statusFields: [
        ...statusFields,
        { key, label: t('plugins.tasks.editor.statusFields.defaultLabel', { index: statusFields.length + 1 }) },
      ],
    });
  };

  const updateStatusField = (index: number, patch: Partial<PluginTaskStatusFieldDef>) => {
    applyDraft({
      ...draft,
      statusFields: (draft.statusFields ?? []).map((status, statusIndex) => (
        statusIndex === index ? { ...status, ...patch } : status
      )),
    });
  };

  const removeStatusField = (index: number) => {
    updateDraft({
      statusFields: (draft.statusFields ?? []).filter((_, statusIndex) => statusIndex !== index),
    });
  };

  // ---- templates -----------------------------------------------------------

  const applyTemplate = (template: PluginTaskScript) => {
    const hasContent = (draft.fields ?? []).length
      + (draft.actions ?? []).length
      + (draft.statusFields ?? []).length > 0
      || draft.name.trim() !== ''
      || (draft.description ?? '').trim() !== ''
      || (draft.scriptBody ?? '').trim() !== BLANK_TASK_SCRIPT_BODY.trim();
    const apply = () => {
      const next = cloneScript({
        ...template,
        id: draft.id,
        enabled: draft.enabled !== false,
        notifyAllowed: draft.notifyAllowed !== false,
      });
      applyDraft(next);
      setPreviewValues(defaultValuesForFields(next.fields ?? []));
      setPreviewStorage({});
      setPreviewStatus({});
      setPreviewOutcome(null);
      setPreviewLogs('');
      message.success(t('plugins.tasks.editor.templates.applied', { name: template.name }));
    };
    if (!hasContent) {
      apply();
      return;
    }
    modal.confirm({
      title: t('plugins.tasks.editor.templates.confirmTitle'),
      content: t('plugins.tasks.editor.templates.confirmContent'),
      okText: t('plugins.tasks.editor.templates.confirmOk'),
      cancelText: t('plugins.tasks.editor.templates.cancel'),
      okButtonProps: { danger: true },
      onOk: apply,
    });
  };

  // ---- code sync -----------------------------------------------------------

  const parseCodeIntoDraft = async (): Promise<PluginTaskScript | null> => {
    try {
      const parsed = await parseTaskScript(codeText);
      const next: PluginTaskScript = {
        ...parsed.script,
        // The id of an existing script is immutable in the visual editor, so
        // syncing code must not silently fork a new script.
        id: isNew ? parsed.script.id : draft.id,
        enabled: draft.enabled !== false,
        notifyAllowed: draft.notifyAllowed !== false,
      };
      setDraft(next);
      setCodeText(serializeTaskScriptHeader(next));
      setCodeDirty(false);
      return next;
    } catch (error) {
      setCodeNotice({
        type: 'error',
        title: t('plugins.tasks.editor.code.syncFailed', {
          error: formatPluginError(error),
        }),
      });
      return null;
    }
  };

  const syncCodeToVisual = async (): Promise<boolean> => {
    setSyncing(true);
    setCodeNotice(null);
    const next = await parseCodeIntoDraft();
    setSyncing(false);
    if (!next) return false;
    setPreviewValues(defaultValuesForFields(next.fields ?? []));
    setPreviewStatus({});
    setPreviewOutcome(null);
    setPreviewLogs('');
    setCodeNotice({
      type: 'success',
      title: t('plugins.tasks.editor.code.syncSuccess', {
        fields: (next.fields ?? []).length,
        actions: (next.actions ?? []).length,
        domains: (next.domains ?? []).length,
      }),
    });
    return true;
  };

  const handleTabChange = async (next: EditorTab) => {
    if (next === tab) return;
    if (tab === 'code' && codeDirty) {
      const synced = await syncCodeToVisual();
      if (!synced) return;
    }
    if (next === 'code') {
      setCodeText(serializeTaskScriptHeader(draft));
      setCodeDirty(false);
      setCodeNotice(null);
    }
    setTab(next);
  };

  // ---- preview -------------------------------------------------------------

  const handlePreviewSourceTaskChange = (value: string) => {
    const taskId = value === NO_SOURCE_TASK ? null : value;
    const task = taskId ? relatedTasks.find((candidate) => candidate.id === taskId) ?? null : null;
    setPreviewSourceTaskId(task?.id ?? null);
    const defaults = defaultValuesForFields(draft.fields ?? []);
    setPreviewValues(task
      ? { ...defaults, ...nonSecretTaskValues(draft.fields ?? [], task.values) }
      : defaults);
    setPreviewStorage({});
    setPreviewStatus({});
    setPreviewOutcome(null);
    setPreviewLogs('');
  };

  const previewSecretValues = React.useMemo(() => {
    const values: Record<string, string> = {};
    for (const field of draft.fields ?? []) {
      if (!field.secret) continue;
      const value = previewValues[field.key];
      if (value !== undefined && value !== null) values[field.key] = String(value);
    }
    return values;
  }, [draft.fields, previewValues]);

  const buildPreviewTarget = async (): Promise<PluginTaskScript | null> => {
    if (tab !== 'code' || !codeDirty) return draft;
    setSyncing(true);
    setCodeNotice(null);
    const next = await parseCodeIntoDraft();
    setSyncing(false);
    return next;
  };

  const runPreview = async (actionId: string | null) => {
    if (previewBusyId || saving) return;
    setPreviewBusyId(actionId ?? SCHEDULE_SENTINEL);
    setPreviewOutcome(null);
    setPreviewLogs('');
    try {
      const target = await buildPreviewTarget();
      if (!target) {
        setPreviewBusyId(null);
        return;
      }
      const valuesForRun = {
        ...defaultValuesForFields(target.fields ?? []),
        ...previewValues,
      };
      setPreviewValues(valuesForRun);
      const result = await previewTaskScript(
        target,
        actionId,
        valuesForRun,
        previewStorage,
        selectedSourceTask?.id ?? null,
      );
      const outcome = result.outcome;
      setPreviewOutcome(outcome);
      setPreviewStorage(result.storage ?? {});
      if (outcome.statusPatch) {
        setPreviewStatus((current) => ({ ...current, ...outcome.statusPatch }));
      }
      if (outcome.patchForm) {
        setPreviewValues((current) => ({ ...current, ...outcome.patchForm }));
      }
      const lines: string[] = [];
      if (outcome.output) lines.push(outcome.output);
      if (outcome.error) lines.push(`[error] ${outcome.error}`);
      setPreviewLogs(lines.join('\n'));
    } catch (error) {
      const failure = formatPluginError(error);
      setPreviewOutcome({ success: false, status: 'failed', error: failure });
      setPreviewLogs(`[error] ${failure}`);
    } finally {
      setPreviewBusyId(null);
    }
  };

  const resetPreview = () => {
    if (previewBusyId) return;
    setPreviewStorage({});
    setPreviewStatus({});
    setPreviewOutcome(null);
    setPreviewLogs('');
  };

  // ---- save ----------------------------------------------------------------

  const handleSave = async () => {
    if (saving) return;
    setSaving(true);
    setSaveError(null);
    try {
      // Parse the code tab first: the header may be the only source of the
      // script name, id and schedule when the user pasted a full file.
      const target = await buildPreviewTarget();
      if (!target) {
        setSaving(false);
        return;
      }
      const id = (isNew ? target.id : draft.id).trim().toLowerCase();
      const name = target.name.trim();
      if (!id) {
        setSaveError(t('plugins.tasks.editor.errors.idRequired'));
        setTab('basic');
        return;
      }
      if (!/^[a-z][a-z0-9-]{0,63}$/.test(id)) {
        setSaveError(t('plugins.tasks.editor.errors.idInvalid'));
        setTab('basic');
        return;
      }
      if (!name) {
        setSaveError(t('plugins.tasks.editor.errors.nameRequired'));
        setTab('basic');
        return;
      }
      const schedule = target.defaultSchedule ?? DEFAULT_SCHEDULE;
      if (schedule.kind === 'cron' && !schedule.expr.trim()) {
        setSaveError(t('plugins.tasks.editor.errors.cronRequired'));
        setTab('basic');
        return;
      }
      const normalizedSchedule: PluginTaskSchedule = schedule.kind === 'cron'
        ? (schedule.timezone?.trim()
          ? { kind: 'cron', expr: schedule.expr, timezone: schedule.timezone.trim() }
          : { kind: 'cron', expr: schedule.expr })
        : schedule;
      const payload: PluginTaskScript = {
        ...target,
        id,
        name,
        version: (target.version ?? '').trim() || '0.1.0',
        description: (target.description ?? '').trim(),
        defaultSchedule: normalizedSchedule,
        defaultTimeoutSecs: Math.min(300, Math.max(1, target.defaultTimeoutSecs ?? 60)),
        domains: target.domains ?? [],
        fields: target.fields ?? [],
        actions: target.actions ?? [],
        statusFields: target.statusFields ?? [],
        scriptBody: target.scriptBody ?? '',
        enabled: target.enabled !== false,
        notifyAllowed: target.notifyAllowed !== false,
      };
      const saved = await saveTaskScript(payload);
      let createdTask: PluginTaskView | null = null;
      if (isNew && createTask) {
        try {
          createdTask = await savePluginTask({
            source: 'script',
            runner: 'sandbox',
            scriptId: saved.id,
            domains: saved.domains ?? [],
            name: saved.name,
            description: saved.description ?? '',
            schedule: saved.defaultSchedule ?? DEFAULT_SCHEDULE,
            timeoutSecs: saved.defaultTimeoutSecs ?? 60,
            enabled: true,
            notifyAllowed: saved.notifyAllowed !== false,
            values: defaultValuesForFields(saved.fields ?? []),
          });
        } catch (error) {
          message.warning(t('plugins.tasks.editor.taskCreateFailed', {
            error: formatPluginError(error),
          }));
        }
      }
      onSaved(saved, createdTask);
    } catch (error) {
      setSaveError(t('plugins.tasks.editor.saveFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  const handleClose = () => {
    if (!saving) onClose();
  };

  // ---- render: visual form -------------------------------------------------

  const fieldTypeOptions = [
    { value: 'text', label: t('plugins.tasks.editor.fieldTypes.text') },
    { value: 'password', label: t('plugins.tasks.editor.fieldTypes.password') },
    { value: 'textarea', label: t('plugins.tasks.editor.fieldTypes.textarea') },
    { value: 'number', label: t('plugins.tasks.editor.fieldTypes.number') },
    { value: 'switch', label: t('plugins.tasks.editor.fieldTypes.switch') },
    { value: 'select', label: t('plugins.tasks.editor.fieldTypes.select') },
    { value: 'segmented', label: t('plugins.tasks.editor.fieldTypes.segmented') },
    { value: 'multiselect', label: t('plugins.tasks.editor.fieldTypes.multiselect') },
  ];
  const actionVariantOptions = [
    { value: 'default', label: t('plugins.tasks.editor.variants.default') },
    { value: 'outline', label: t('plugins.tasks.editor.variants.outline') },
    { value: 'destructive', label: t('plugins.tasks.editor.variants.destructive') },
  ];
  const actionPlacementOptions = [
    { value: 'footer', label: t('plugins.tasks.editor.placements.footer') },
    { value: 'inline', label: t('plugins.tasks.editor.placements.inline') },
  ];

  const renderFieldCard = (field: PluginTaskFieldDef, index: number) => {
    const conditionOptions = (draft.fields ?? [])
      .filter((candidate) => candidate.key !== field.key)
      .map((candidate) => ({ value: candidate.key, label: candidate.label || candidate.key }));
    const conditionTarget = (draft.fields ?? []).find(
      (candidate) => candidate.key === field.when?.key,
    );
    const conditionValueOptions = conditionTarget?.options?.length
      ? [
        ...conditionTarget.options,
        ...(field.when?.equals
          && !conditionTarget.options.some((option) => option.value === field.when?.equals)
          ? [{ value: field.when.equals, label: field.when.equals }]
          : []),
      ]
      : null;

    return (
      <div className={styles.itemCard} key={index}>
        <div className={styles.itemRow}>
          <div className={`${styles.miniField} ${styles.fieldKeyField}`}>
            <span className={styles.miniLabel}>{t('plugins.tasks.editor.fields.keyLabel')}</span>
            <Input
              value={field.key}
              placeholder={t('plugins.tasks.editor.fields.keyPlaceholder')}
              onChange={(event) => updateFieldKey(index, event.target.value)}
            />
          </div>
          <div className={`${styles.miniField} ${styles.fieldLabelField}`}>
            <span className={styles.miniLabel}>{t('plugins.tasks.editor.fields.labelLabel')}</span>
            <Input
              value={field.label}
              placeholder={t('plugins.tasks.editor.fields.labelPlaceholder')}
              onChange={(event) => updateField(index, { label: event.target.value })}
            />
          </div>
          <div className={`${styles.miniField} ${styles.fieldTypeField}`}>
            <span className={styles.miniLabel}>{t('plugins.tasks.editor.fields.typeLabel')}</span>
            <Select
              className={styles.fieldTypeSelect}
              value={field.type}
              options={fieldTypeOptions}
              popupMatchSelectWidth={false}
              onChange={(value) => updateFieldType(index, value)}
            />
          </div>
          <div className={styles.itemButtons}>
            <Tooltip title={t('plugins.tasks.editor.moveUp')}>
              <button
                type="button"
                className={styles.iconButton}
                disabled={index === 0}
                aria-label={t('plugins.tasks.editor.moveUp')}
                onClick={() => moveField(index, -1)}
              >
                <ArrowUp size={14} aria-hidden="true" />
              </button>
            </Tooltip>
            <Tooltip title={t('plugins.tasks.editor.moveDown')}>
              <button
                type="button"
                className={styles.iconButton}
                disabled={index === (draft.fields ?? []).length - 1}
                aria-label={t('plugins.tasks.editor.moveDown')}
                onClick={() => moveField(index, 1)}
              >
                <ArrowDown size={14} aria-hidden="true" />
              </button>
            </Tooltip>
            <Tooltip title={t('plugins.tasks.editor.remove')}>
              <button
                type="button"
                className={styles.iconButton}
                aria-label={t('plugins.tasks.editor.remove')}
                onClick={() => removeField(index)}
              >
                <Trash2 size={14} aria-hidden="true" />
              </button>
            </Tooltip>
          </div>
        </div>
        <div className={styles.flagRow}>
          <Checkbox
            checked={Boolean(field.required)}
            onChange={(event) => updateField(index, { required: event.target.checked })}
          >
            {t('plugins.tasks.editor.fields.required')}
          </Checkbox>
          <Checkbox
            checked={Boolean(field.secret) || field.type === 'password'}
            disabled={field.type === 'password'}
            onChange={(event) => updateField(index, { secret: event.target.checked })}
          >
            {t('plugins.tasks.editor.fields.secret')}
          </Checkbox>
          <Checkbox
            checked={field.group === 'advanced'}
            onChange={(event) => updateField(index, {
              group: event.target.checked ? 'advanced' : 'basic',
            })}
          >
            {t('plugins.tasks.editor.fields.advanced')}
          </Checkbox>
        </div>
        <div className={styles.miniField}>
          <span className={styles.miniLabel}>{t('plugins.tasks.editor.fields.placeholderLabel')}</span>
          <Input
            value={field.placeholder ?? ''}
            placeholder={t('plugins.tasks.editor.fields.placeholderPlaceholder')}
            onChange={(event) => updateField(index, { placeholder: event.target.value })}
          />
        </div>
        <div className={styles.miniField}>
          <span className={styles.miniLabel}>{t('plugins.tasks.editor.fields.descriptionLabel')}</span>
          <Input.TextArea
            value={field.description ?? ''}
            autoSize={{ minRows: 2, maxRows: 4 }}
            placeholder={t('plugins.tasks.editor.fields.descriptionPlaceholder')}
            onChange={(event) => updateField(index, { description: event.target.value })}
          />
        </div>
        {field.type === 'number' ? (
          <div className={styles.numberRow}>
            <InputNumber
              className={styles.numberInput}
              value={field.min ?? null}
              placeholder={t('plugins.tasks.editor.fields.min')}
              onChange={(value) => updateField(index, { min: value ?? null })}
            />
            <InputNumber
              className={styles.numberInput}
              value={field.max ?? null}
              placeholder={t('plugins.tasks.editor.fields.max')}
              onChange={(value) => updateField(index, { max: value ?? null })}
            />
            <Input
              className={styles.unitInput}
              value={field.unit ?? ''}
              placeholder={t('plugins.tasks.editor.fields.unitPlaceholder')}
              onChange={(event) => updateField(index, { unit: event.target.value })}
            />
          </div>
        ) : null}
        {isOptionFieldType(field.type) ? (
          <div className={styles.optionList}>
            {(field.options ?? []).map((option, optionIndex) => (
              <div className={styles.optionRow} key={optionIndex}>
                <Input
                  className={styles.optionInput}
                  value={option.value}
                  placeholder={t('plugins.tasks.editor.fields.optionValuePlaceholder')}
                  onChange={(event) => updateFieldOption(index, optionIndex, {
                    value: event.target.value,
                  })}
                />
                <Input
                  className={styles.optionInput}
                  value={option.label}
                  placeholder={t('plugins.tasks.editor.fields.optionLabelPlaceholder')}
                  onChange={(event) => updateFieldOption(index, optionIndex, {
                    label: event.target.value,
                  })}
                />
                <button
                  type="button"
                  className={styles.iconButton}
                  aria-label={t('plugins.tasks.editor.fields.removeOption')}
                  onClick={() => removeFieldOption(index, optionIndex)}
                >
                  <Trash2 size={13} aria-hidden="true" />
                </button>
              </div>
            ))}
            <button
              type="button"
              className={styles.textButton}
              onClick={() => addFieldOption(index)}
            >
              <Plus size={12} aria-hidden="true" />
              <span>{t('plugins.tasks.editor.fields.addOption')}</span>
            </button>
          </div>
        ) : null}
        {conditionOptions.length > 0 ? (
          <div className={styles.conditionRow}>
            <span className={styles.conditionLabel}>
              {t('plugins.tasks.editor.fields.when')}
            </span>
            <Select
              className={styles.conditionSelect}
              allowClear
              value={field.when?.key}
              placeholder={t('plugins.tasks.editor.fields.whenNone')}
              options={conditionOptions}
              popupMatchSelectWidth={false}
              onChange={(value) => updateConditionKey(index, value)}
            />
            <span className={styles.conditionLabel}>
              {t('plugins.tasks.editor.fields.whenEquals')}
            </span>
            {conditionValueOptions ? (
              <Select
                className={styles.conditionValue}
                value={field.when?.equals}
                placeholder={t('plugins.tasks.editor.fields.whenEqualsPlaceholder')}
                options={conditionValueOptions}
                disabled={!field.when}
                popupMatchSelectWidth={false}
                onChange={(value) => updateConditionEquals(index, value)}
              />
            ) : (
              <Input
                className={styles.conditionValue}
                value={field.when?.equals ?? ''}
                placeholder={t('plugins.tasks.editor.fields.whenEqualsPlaceholder')}
                disabled={!field.when}
                onChange={(event) => updateConditionEquals(index, event.target.value)}
              />
            )}
          </div>
        ) : null}
      </div>
    );
  };

  const renderActionCard = (action: PluginTaskActionDef, index: number) => {
    const fieldOptions = (draft.fields ?? []).map((field) => ({
      value: field.key,
      label: field.label || field.key,
    }));
    return (
      <div className={styles.itemCard} key={index}>
        <div className={styles.itemRow}>
          <Input
            className={styles.fieldKeyInput}
            value={action.id}
            placeholder={t('plugins.tasks.editor.actions.idPlaceholder')}
            onChange={(event) => updateAction(index, { id: event.target.value })}
          />
          <Input
            className={styles.fieldLabelInput}
            value={action.label}
            placeholder={t('plugins.tasks.editor.actions.labelPlaceholder')}
            onChange={(event) => updateAction(index, { label: event.target.value })}
          />
          <div className={styles.itemButtons}>
            <Tooltip title={t('plugins.tasks.editor.moveUp')}>
              <button
                type="button"
                className={styles.iconButton}
                disabled={index === 0}
                aria-label={t('plugins.tasks.editor.moveUp')}
                onClick={() => moveAction(index, -1)}
              >
                <ArrowUp size={14} aria-hidden="true" />
              </button>
            </Tooltip>
            <Tooltip title={t('plugins.tasks.editor.moveDown')}>
              <button
                type="button"
                className={styles.iconButton}
                disabled={index === (draft.actions ?? []).length - 1}
                aria-label={t('plugins.tasks.editor.moveDown')}
                onClick={() => moveAction(index, 1)}
              >
                <ArrowDown size={14} aria-hidden="true" />
              </button>
            </Tooltip>
            <Tooltip title={t('plugins.tasks.editor.remove')}>
              <button
                type="button"
                className={styles.iconButton}
                aria-label={t('plugins.tasks.editor.remove')}
                onClick={() => updateDraft({
                  actions: (draft.actions ?? []).filter((_, actionIndex) => actionIndex !== index),
                })}
              >
                <Trash2 size={14} aria-hidden="true" />
              </button>
            </Tooltip>
          </div>
        </div>
        <div className={styles.itemRow}>
          <Select
            className={styles.typeSelect}
            value={action.variant ?? 'outline'}
            options={actionVariantOptions}
            popupMatchSelectWidth={false}
            onChange={(value) => updateAction(index, { variant: value })}
          />
          <Select
            className={styles.placementSelect}
            value={action.placement ?? 'footer'}
            options={actionPlacementOptions}
            popupMatchSelectWidth={false}
            onChange={(value) => updateActionPlacement(index, value)}
          />
          {action.placement === 'inline' ? (
            <Select
              className={styles.fieldSelect}
              value={action.attachToField ?? undefined}
              placeholder={t('plugins.tasks.editor.actions.attachPlaceholder')}
              options={fieldOptions}
              popupMatchSelectWidth={false}
              onChange={(value) => updateAction(index, { attachToField: value })}
            />
          ) : null}
          <InputNumber
            className={styles.cooldownInput}
            min={0}
            max={3600}
            value={action.cooldownSeconds ?? null}
            placeholder={t('plugins.tasks.editor.actions.cooldown')}
            suffix={t('plugins.tasks.editor.actions.secondsUnit')}
            onChange={(value) => updateAction(index, { cooldownSeconds: value ?? null })}
          />
        </div>
        <Input
          value={action.confirm ?? ''}
          placeholder={t('plugins.tasks.editor.actions.confirmPlaceholder')}
          onChange={(event) => updateAction(index, {
            confirm: event.target.value || null,
          })}
        />
      </div>
    );
  };

  const renderStatusFieldCard = (status: PluginTaskStatusFieldDef, index: number) => (
    <div className={styles.itemCard} key={index}>
      <div className={styles.itemRow}>
        <Input
          className={styles.fieldKeyInput}
          value={status.key}
          placeholder={t('plugins.tasks.editor.statusFields.keyPlaceholder')}
          onChange={(event) => updateStatusField(index, { key: event.target.value })}
        />
        <Input
          className={styles.fieldLabelInput}
          value={status.label}
          placeholder={t('plugins.tasks.editor.statusFields.labelPlaceholder')}
          onChange={(event) => updateStatusField(index, { label: event.target.value })}
        />
        <div className={styles.itemButtons}>
          <Tooltip title={t('plugins.tasks.editor.remove')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('plugins.tasks.editor.remove')}
              onClick={() => removeStatusField(index)}
            >
              <Trash2 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>
    </div>
  );

  const renderSectionHeader = (
    title: string,
    description: string,
    count: number,
    addLabel: string,
    onAdd: () => void,
  ) => (
    <div className={styles.sectionHeader}>
      <div className={styles.sectionHeading}>
        <h3 className={styles.sectionTitle}>{title}</h3>
        <p className={styles.sectionDescription}>{description}</p>
      </div>
      <span className={styles.sectionCount}>{count}</span>
      <button type="button" className={styles.actionButton} onClick={onAdd}>
        <Plus size={14} aria-hidden="true" />
        <span>{addLabel}</span>
      </button>
    </div>
  );

  const renderVisualTab = () => {
    const fields = draft.fields ?? [];
    const actions = draft.actions ?? [];
    const statusFields = draft.statusFields ?? [];
    return (
      <>
        <div className={styles.templateBar}>
          <span className={styles.templateLabel}>
            {t('plugins.tasks.editor.templates.label')}
          </span>
          <div className={styles.templateActions}>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => applyTemplate(createLoginCheckinTemplate())}
            >
              <Wand2 size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.editor.templates.loginCheckin')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => applyTemplate(createWebWatchTemplate())}
            >
              <Wand2 size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.editor.templates.webWatch')}</span>
            </button>
          </div>
        </div>

        <section className={styles.section}>
          {renderSectionHeader(
            t('plugins.tasks.editor.fields.title'),
            t('plugins.tasks.editor.fields.description'),
            fields.length,
            t('plugins.tasks.editor.fields.add'),
            addField,
          )}
          <div className={styles.sectionBody}>
            {fields.length === 0 ? (
              <div className={styles.emptyHint}>{t('plugins.tasks.editor.fields.empty')}</div>
            ) : fields.map(renderFieldCard)}
          </div>
        </section>

        <section className={styles.section}>
          {renderSectionHeader(
            t('plugins.tasks.editor.actions.title'),
            t('plugins.tasks.editor.actions.description'),
            actions.length,
            t('plugins.tasks.editor.actions.add'),
            addAction,
          )}
          <div className={styles.sectionBody}>
            {actions.length === 0 ? (
              <div className={styles.emptyHint}>{t('plugins.tasks.editor.actions.empty')}</div>
            ) : actions.map(renderActionCard)}
          </div>
        </section>

        <section className={styles.section}>
          {renderSectionHeader(
            t('plugins.tasks.editor.statusFields.title'),
            t('plugins.tasks.editor.statusFields.description'),
            statusFields.length,
            t('plugins.tasks.editor.statusFields.add'),
            addStatusField,
          )}
          <div className={styles.sectionBody}>
            {statusFields.length === 0 ? (
              <div className={styles.emptyHint}>{t('plugins.tasks.editor.statusFields.empty')}</div>
            ) : statusFields.map(renderStatusFieldCard)}
          </div>
        </section>
      </>
    );
  };

  // ---- render: basic info and permissions ----------------------------------

  const renderBasicTab = () => {
    const schedule = draft.defaultSchedule ?? DEFAULT_SCHEDULE;
    const domains = draft.domains ?? [];
    const addDomains = () => {
      const parsed = parseScriptDomainsInput(newDomain);
      if (parsed.length === 0) return;
      updateDraft({ domains: [...new Set([...domains, ...parsed])] });
      setNewDomain('');
    };
    return (
      <>
        <section className={styles.section}>
          <div className={styles.sectionHeader}>
            <div className={styles.sectionHeading}>
              <h3 className={styles.sectionTitle}>{t('plugins.tasks.editor.basic.identitySection')}</h3>
              <p className={styles.sectionDescription}>
                {t('plugins.tasks.editor.basic.identityDescription')}
              </p>
            </div>
          </div>
          <div className={styles.sectionBody}>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.id')}</span>
              <div className={styles.formControl}>
                <Input
                  className={styles.monoInput}
                  value={draft.id}
                  disabled={!isNew}
                  placeholder={t('plugins.tasks.editor.basic.idPlaceholder')}
                  onChange={(event) => updateDraft({ id: event.target.value })}
                />
                <span className={styles.formHelper}>
                  {isNew
                    ? t('plugins.tasks.editor.basic.idHint')
                    : t('plugins.tasks.editor.basic.idReadonly')}
                </span>
              </div>
            </div>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.name')}</span>
              <div className={styles.formControl}>
                <Input
                  value={draft.name}
                  maxLength={100}
                  placeholder={t('plugins.tasks.editor.basic.namePlaceholder')}
                  onChange={(event) => updateDraft({ name: event.target.value })}
                />
              </div>
            </div>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.version')}</span>
              <div className={styles.formControl}>
                <Input
                  className={styles.shortInput}
                  value={draft.version ?? ''}
                  maxLength={40}
                  placeholder="0.1.0"
                  onChange={(event) => updateDraft({ version: event.target.value })}
                />
              </div>
            </div>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.description')}</span>
              <div className={styles.formControl}>
                <Input.TextArea
                  value={draft.description ?? ''}
                  maxLength={2000}
                  autoSize={{ minRows: 2, maxRows: 4 }}
                  placeholder={t('plugins.tasks.editor.basic.descriptionPlaceholder')}
                  onChange={(event) => updateDraft({ description: event.target.value })}
                />
              </div>
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <div className={styles.sectionHeader}>
            <div className={styles.sectionHeading}>
              <h3 className={styles.sectionTitle}>{t('plugins.tasks.editor.basic.scheduleSection')}</h3>
              <p className={styles.sectionDescription}>
                {t('plugins.tasks.editor.basic.scheduleDescription')}
              </p>
            </div>
          </div>
          <div className={styles.sectionBody}>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.scheduleMode')}</span>
              <div className={styles.formControl}>
                <SegmentedTabs<'cron' | 'interval'>
                  value={schedule.kind}
                  ariaLabel={t('plugins.tasks.editor.basic.scheduleMode')}
                  options={[
                    { value: 'cron', label: t('plugins.tasks.editor.basic.modeCron') },
                    { value: 'interval', label: t('plugins.tasks.editor.basic.modeInterval') },
                  ]}
                  onChange={(value) => {
                    if (value === 'cron') {
                      updateDraft({
                        defaultSchedule: { kind: 'cron', expr: '0 9 * * *' },
                      });
                    } else {
                      updateDraft({ defaultSchedule: { kind: 'interval', minutes: 30 } });
                    }
                  }}
                />
              </div>
            </div>
            {schedule.kind === 'cron' ? (
              <>
                <div className={styles.formRow}>
                  <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.cron')}</span>
                  <div className={styles.formControl}>
                    <Input
                      className={styles.cronInput}
                      value={schedule.expr}
                      placeholder={t('plugins.tasks.editor.basic.cronPlaceholder')}
                      onChange={(event) => updateCronSchedule({ expr: event.target.value })}
                    />
                    <span className={styles.formHelper}>
                      {t('plugins.tasks.editor.basic.cronHint')}
                    </span>
                  </div>
                </div>
                <div className={styles.formRow}>
                  <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.presets')}</span>
                  <div className={styles.formControl}>
                    <div className={styles.presetRow}>
                      {TASK_CRON_PRESETS.map((preset) => (
                        <button
                          type="button"
                          key={preset.id}
                          className={`${styles.presetButton} ${schedule.expr === preset.expr ? styles.presetButtonActive : ''}`}
                          onClick={() => updateCronSchedule({ expr: preset.expr })}
                        >
                          {cronPresetLabel(preset.id)}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
                <div className={styles.formRow}>
                  <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.timezone')}</span>
                  <div className={styles.formControl}>
                    <Select
                      className={styles.timezoneSelect}
                      allowClear
                      value={schedule.timezone?.trim() || undefined}
                      placeholder={t('plugins.tasks.editor.basic.timezoneDefault')}
                      options={taskTimezoneOptions(schedule.timezone).map((zone) => ({
                        value: zone,
                        label: zone,
                      }))}
                      popupMatchSelectWidth={false}
                      onChange={(value) => updateCronSchedule({
                        timezone: typeof value === 'string' && value ? value : null,
                      })}
                    />
                    <span className={styles.formHelper}>
                      {t('plugins.tasks.editor.basic.timezoneHint')}
                    </span>
                  </div>
                </div>
              </>
            ) : (
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.interval')}</span>
                <div className={styles.formControl}>
                  <InputNumber
                    className={styles.numberInput}
                    min={1}
                    max={43200}
                    value={schedule.minutes}
                    suffix={t('plugins.tasks.editor.basic.minutesUnit')}
                    onChange={(value) => updateDraft({
                      defaultSchedule: { kind: 'interval', minutes: value ?? 30 },
                    })}
                  />
                  <span className={styles.formHelper}>
                    {t('plugins.tasks.editor.basic.intervalHint')}
                  </span>
                </div>
              </div>
            )}
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.timeout')}</span>
              <div className={styles.formControl}>
                <InputNumber
                  className={styles.numberInput}
                  min={1}
                  max={300}
                  value={draft.defaultTimeoutSecs ?? 60}
                  suffix={t('plugins.tasks.editor.basic.secondsUnit')}
                  onChange={(value) => updateDraft({ defaultTimeoutSecs: value ?? 60 })}
                />
                <span className={styles.formHelper}>
                  {t('plugins.tasks.editor.basic.timeoutHint')}
                </span>
              </div>
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <div className={styles.sectionHeader}>
            <div className={styles.sectionHeading}>
              <h3 className={styles.sectionTitle}>{t('plugins.tasks.editor.basic.permissionsSection')}</h3>
            </div>
          </div>
          <div className={styles.sectionBody}>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.domains')}</span>
              <div className={styles.formControl}>
                <div className={styles.domainList}>
                  {domains.length === 0 ? (
                    <span className={styles.emptyHintInline}>
                      {t('plugins.tasks.editor.basic.domainsEmpty')}
                    </span>
                  ) : domains.map((domain) => (
                    <span className={styles.domainPill} key={domain}>
                      <span className={styles.domainText}>{domain}</span>
                      <button
                        type="button"
                        className={styles.domainRemove}
                        aria-label={t('plugins.tasks.editor.basic.removeDomain')}
                        onClick={() => updateDraft({
                          domains: domains.filter((item) => item !== domain),
                        })}
                      >
                        <X size={11} aria-hidden="true" />
                      </button>
                    </span>
                  ))}
                </div>
                <div className={styles.domainAddRow}>
                  <Input
                    className={styles.domainInput}
                    value={newDomain}
                    placeholder={t('plugins.tasks.editor.basic.domainPlaceholder')}
                    onChange={(event) => setNewDomain(event.target.value)}
                    onPressEnter={addDomains}
                  />
                  <button
                    type="button"
                    className={styles.actionButton}
                    disabled={!newDomain.trim()}
                    onClick={addDomains}
                  >
                    <Plus size={14} aria-hidden="true" />
                    <span>{t('plugins.tasks.editor.basic.addDomain')}</span>
                  </button>
                </div>
                <span className={styles.formHelper}>
                  {t('plugins.tasks.editor.basic.domainsHint')}
                </span>
              </div>
            </div>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.notify')}</span>
              <div className={styles.formControl}>
                <span className={styles.inlineSwitchRow}>
                  <Switch
                    checked={Boolean(draft.declaresNotify)}
                    onChange={(checked) => updateDraft({ declaresNotify: checked })}
                  />
                  <span className={styles.switchHint}>
                    {t('plugins.tasks.editor.basic.notifySwitchHint')}
                  </span>
                </span>
                <InlineNotice
                  type={draft.declaresNotify ? 'info' : 'warning'}
                  title={draft.declaresNotify
                    ? t('plugins.tasks.editor.basic.notifyHint')
                    : t('plugins.tasks.editor.basic.notifyOffNotice')}
                  description={draft.declaresNotify
                    ? undefined
                    : t('plugins.tasks.editor.basic.notifyHint')}
                />
              </div>
            </div>
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.editor.basic.captcha')}</span>
              <div className={styles.formControl}>
                <span className={styles.inlineSwitchRow}>
                  <Switch
                    checked={Boolean(draft.declaresCaptcha)}
                    onChange={(checked) => updateDraft({ declaresCaptcha: checked })}
                  />
                  <span className={styles.switchHint}>
                    {t('plugins.tasks.editor.basic.captchaSwitchHint')}
                  </span>
                </span>
                <InlineNotice
                  type={draft.declaresCaptcha ? 'info' : 'warning'}
                  title={draft.declaresCaptcha
                    ? t('plugins.tasks.editor.basic.captchaHint')
                    : t('plugins.tasks.editor.basic.captchaOffNotice')}
                  description={draft.declaresCaptcha
                    ? undefined
                    : t('plugins.tasks.editor.basic.captchaHint')}
                />
              </div>
            </div>
          </div>
        </section>
      </>
    );
  };

  // ---- render: code --------------------------------------------------------

  const renderCodeTab = () => (
    <div className={styles.codePane}>
      <div className={styles.codeToolbar}>
        <button
          type="button"
          className={styles.actionButton}
          disabled={!codeDirty || syncing}
          onClick={() => void syncCodeToVisual()}
        >
          {syncing ? (
            <Loader2 size={14} className={styles.spin} aria-hidden="true" />
          ) : (
            <RefreshCw size={14} aria-hidden="true" />
          )}
          <span>{syncing
            ? t('plugins.tasks.editor.code.syncing')
            : t('plugins.tasks.editor.code.sync')}</span>
        </button>
        <span className={codeDirty ? styles.codeDirty : styles.codeSynced}>
          {codeDirty
            ? t('plugins.tasks.editor.code.dirty')
            : t('plugins.tasks.editor.code.synced')}
        </span>
      </div>
      {codeNotice ? <InlineNotice type={codeNotice.type} title={codeNotice.title} /> : null}
      <span className={styles.codeHint}>{t('plugins.tasks.editor.code.hint')}</span>
      <div className={styles.codeEditor}>
        <PlainTextEditor
          value={codeText}
          readOnly={false}
          language="javascript"
          fillHeight
          onChange={(value) => {
            setCodeText(value);
            setCodeDirty(true);
            setCodeNotice(null);
            setSaveError(null);
          }}
        />
      </div>
    </div>
  );

  // ---- render: preview -----------------------------------------------------

  const previewHasSecretFields = taskHasSecretFields(draft.fields ?? []);
  const previewSavedSecrets = selectedSourceTask?.savedSecrets ?? EMPTY_SAVED_SECRETS;

  const renderPreviewPane = () => (
    <div className={styles.rightPane}>
      <div className={styles.previewHeader}>
        <span className={styles.previewTitle}>{t('plugins.tasks.editor.preview.title')}</span>
        <div className={styles.previewActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={Boolean(previewBusyId) || saving}
            onClick={() => void runPreview(null)}
          >
            {previewBusyId === SCHEDULE_SENTINEL ? (
              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            ) : (
              <Play size={14} aria-hidden="true" />
            )}
            <span>{previewBusyId === SCHEDULE_SENTINEL
              ? t('plugins.tasks.editor.preview.running')
              : t('plugins.tasks.editor.preview.runSchedule')}</span>
          </button>
          <Tooltip title={t('plugins.tasks.editor.preview.reset')}>
            <button
              type="button"
              className={styles.iconButton}
              disabled={Boolean(previewBusyId)}
              aria-label={t('plugins.tasks.editor.preview.reset')}
              onClick={resetPreview}
            >
              <RotateCcw size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>
      <div className={styles.previewContext}>
        <InlineNotice
          type="info"
          title={!selectedSourceTask && previewHasSecretFields
            ? t('plugins.tasks.editor.preview.secretNotStoredNotice')
            : t('plugins.tasks.editor.preview.scriptBoundaryNotice')}
        />
        {!isNew && relatedTasks.length > 0 ? (
          <div className={styles.previewSourceRow}>
            <span className={styles.previewSourceLabel}>
              {t('plugins.tasks.editor.preview.sourceTaskLabel')}
            </span>
            <Select
              className={styles.previewSourceSelect}
              value={selectedSourceTask?.id ?? NO_SOURCE_TASK}
              options={[
                {
                  value: NO_SOURCE_TASK,
                  label: t('plugins.tasks.editor.preview.sourceTaskNone'),
                },
                ...relatedTasks.map((task) => ({
                  value: task.id,
                  label: `${task.name} · ${taskStatusLabel(task.lastStatus, t)}`,
                })),
              ]}
              popupMatchSelectWidth={false}
              onChange={(value) => handlePreviewSourceTaskChange(String(value))}
            />
            {selectedSourceTask && onOpenTaskConfig ? (
              <button
                type="button"
                className={styles.textButton}
                onClick={() => onOpenTaskConfig(selectedSourceTask)}
              >
                <Settings2 size={13} aria-hidden="true" />
                <span>{t('plugins.tasks.editor.preview.configureTask')}</span>
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
      <div className={styles.previewScroll}>
        <TaskDeclarativeForm
          fields={draft.fields ?? []}
          values={previewValues}
          onValueChange={(key, value) => setPreviewValues((current) => ({
            ...current,
            [key]: value,
          }))}
          savedSecrets={previewSavedSecrets}
          savedSecretsLocked={Boolean(selectedSourceTask)}
          secretValues={previewSecretValues}
          clearSecrets={EMPTY_CLEAR_SECRETS}
          onSecretChange={(key, value) => setPreviewValues((current) => ({
            ...current,
            [key]: value,
          }))}
          onClearSecretChange={() => undefined}
          actions={draft.actions ?? []}
          onAction={(action) => runPreview(action.id)}
          actionBusyId={previewBusyId}
          statusFields={draft.statusFields ?? []}
          statusSummary={previewStatus}
          feedback={previewOutcome ? { outcome: previewOutcome } : null}
        />
      </div>
      <div className={styles.logBlock}>
        <div className={styles.logHeader}>
          <span className={styles.logTitle}>{t('plugins.tasks.editor.preview.logTitle')}</span>
          {previewOutcome ? (
            <span className={styles.logMeta}>
              <span>
                {previewOutcome.success
                  ? t('plugins.tasks.status.success')
                  : t('plugins.tasks.status.failed')}
              </span>
              <span>{formatTaskDuration(previewOutcome.durationMs)}</span>
            </span>
          ) : null}
        </div>
        <InlineNotice type="warning" title={t('plugins.tasks.editor.preview.previewNotice')} />
        {previewLogs ? (
          <pre className={styles.logPre}>{previewLogs}</pre>
        ) : previewOutcome ? (
          <div className={styles.logEmpty}>{t('plugins.tasks.editor.preview.logNoOutput')}</div>
        ) : (
          <div className={styles.logEmpty}>{t('plugins.tasks.editor.preview.logEmpty')}</div>
        )}
      </div>
    </div>
  );

  const tabOptions: SegmentedTabsOption<EditorTab>[] = [
    { value: 'ui', label: t('plugins.tasks.editor.tabs.ui') },
    { value: 'basic', label: t('plugins.tasks.editor.tabs.basic') },
    { value: 'code', label: t('plugins.tasks.editor.tabs.code') },
  ];

  return (
    <Modal
      open={open}
      width="min(1200px, 94vw)"
      title={isNew
        ? t('plugins.tasks.editor.title.new')
        : t('plugins.tasks.editor.title.edit', { name: script?.name ?? draft.name })}
      onCancel={handleClose}
      rootClassName={styles.modalRoot}
      closable={!saving}
      mask={{ closable: !saving }}
      destroyOnHidden
      footer={(
        <div className={styles.footerBar}>
          {isNew ? (
            <Checkbox
              className={styles.footerCheck}
              checked={createTask}
              disabled={saving}
              onChange={(event) => setCreateTask(event.target.checked)}
            >
              {t('plugins.tasks.editor.createDefaultTask')}
            </Checkbox>
          ) : null}
          <div className={styles.footerButtons}>
            <button
              type="button"
              className={styles.actionButton}
              disabled={saving}
              onClick={handleClose}
            >
              <X size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.editor.cancel')}</span>
            </button>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              disabled={saving}
              onClick={() => void handleSave()}
            >
              {saving ? (
                <Loader2 size={14} className={styles.spin} aria-hidden="true" />
              ) : (
                <Save size={14} aria-hidden="true" />
              )}
              <span>{saving
                ? t('plugins.tasks.editor.saving')
                : t('plugins.tasks.editor.save')}</span>
            </button>
          </div>
        </div>
      )}
      styles={{ body: { display: 'flex', flexDirection: 'column', minHeight: 0 } }}
    >
      <div className={styles.editorShell}>
        <div className={styles.leftPane}>
          <div className={styles.tabRow}>
            <SegmentedTabs<EditorTab>
              block
              role="tablist"
              className={styles.tabSegmented}
              value={tab}
              ariaLabel={t('plugins.tasks.title')}
              options={tabOptions}
              onChange={(value) => void handleTabChange(value)}
            />
            <span className={styles.tabIcon} aria-hidden="true">
              <FileCode2 size={15} />
            </span>
          </div>
          {saveError ? <InlineNotice type="error" title={saveError} /> : null}
          {tab === 'code' ? (
            renderCodeTab()
          ) : (
            <div className={styles.leftScroll}>
              {tab === 'ui' ? renderVisualTab() : renderBasicTab()}
            </div>
          )}
        </div>
        {renderPreviewPane()}
      </div>
    </Modal>
  );
};

export default TaskScriptEditorModal;
