import React from 'react';
import { App, Input, InputNumber, Modal, Select, Tooltip } from '@/ui';
import { Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  setPluginProviderOverrides,
  updateCustomChannel,
  type CustomBodyOverride,
  type CustomBodyOverrideOp,
  type CustomChannelView,
  type CustomHeaderOverride,
} from '@/services';
import {
  HEADER_USER_AGENT_PRESETS,
  userAgentPresetToHeaderEntry,
} from '@/features/coding/shared/providerHeaders/headerPresets';
import {
  isBlankHeaderOverride,
  isMeaningfulBodyOverride,
  isMeaningfulHeaderOverride,
  parseBodyOverrideValue,
  sanitizeHeaderOverrides,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

/** Generic override-editing target shared by custom channels and plugin channels. */
export interface CustomChannelOverrideTarget {
  id: string;
  name: string;
  kind: 'custom' | 'plugin';
  headerOverrides?: CustomHeaderOverride[];
  bodyOverrides?: CustomBodyOverride[];
}

export type CustomChannelOverrideSaveResult =
  | { kind: 'custom'; channel: CustomChannelView }
  | {
    kind: 'plugin';
    providerId: string;
    headerOverrides: CustomHeaderOverride[];
    bodyOverrides: CustomBodyOverride[];
  };

interface CustomChannelOverrideModalProps {
  open: boolean;
  target: CustomChannelOverrideTarget | null;
  onClose: () => void;
  onSaved: (result: CustomChannelOverrideSaveResult) => void;
}

type OverrideTab = 'headers' | 'body';

interface BodyOverrideDraft {
  op: CustomBodyOverrideOp;
  path: string;
  valueText: string;
  from: string;
  to: string;
  index: number | null;
  matchPath: string;
  matchEq: string;
}

function emptyHeaderRow(): CustomHeaderOverride {
  return { op: 'set', name: '', value: '', from: '', to: '' };
}

function emptyBodyRow(): BodyOverrideDraft {
  return {
    op: 'set',
    path: '',
    valueText: '',
    from: '',
    to: '',
    index: 0,
    matchPath: '',
    matchEq: '',
  };
}

function bodyValueToText(value: unknown): string {
  if (value === undefined) {
    return '';
  }
  try {
    return JSON.stringify(value) ?? '';
  } catch {
    return String(value);
  }
}

function toBodyDraft(entry: CustomBodyOverride): BodyOverrideDraft {
  return {
    op: entry.op,
    path: entry.path ?? '',
    valueText: bodyValueToText(entry.value),
    from: entry.from ?? '',
    to: entry.to ?? '',
    index: typeof entry.index === 'number' ? entry.index : 0,
    matchPath: entry.match?.path ?? '',
    matchEq: entry.match?.eq ?? '',
  };
}

function buildBodyOverride(draft: BodyOverrideDraft): CustomBodyOverride {
  const path = draft.path.trim();
  const base = {
    path,
    from: '',
    to: '',
    value: undefined as unknown,
  };
  switch (draft.op) {
    case 'set':
    case 'set_if_absent':
    case 'array_append':
    case 'array_prepend':
      return {
        ...base,
        op: draft.op,
        value: parseBodyOverrideValue(draft.valueText).value,
      };
    case 'delete':
      return { ...base, op: draft.op };
    case 'rename':
    case 'copy':
      return {
        op: draft.op,
        path: '',
        from: draft.from.trim(),
        to: draft.to.trim(),
        value: undefined,
      };
    case 'array_insert':
      return {
        ...base,
        op: draft.op,
        index: draft.index ?? 0,
        value: parseBodyOverrideValue(draft.valueText).value,
      };
    case 'array_remove':
      return {
        ...base,
        op: draft.op,
        match: {
          path: draft.matchPath.trim(),
          eq: draft.matchEq,
        },
      };
    default:
      return { ...base, op: 'set', value: '' };
  }
}

function isBlankBodyDraft(draft: BodyOverrideDraft): boolean {
  return draft.path.trim() === ''
    && draft.valueText.trim() === ''
    && draft.from.trim() === ''
    && draft.to.trim() === ''
    && draft.matchPath.trim() === ''
    && draft.matchEq === '';
}

/** Header/body override rules applied right before a request reaches upstream. */
const CustomChannelOverrideModal: React.FC<CustomChannelOverrideModalProps> = ({
  open,
  target,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  const [tab, setTab] = React.useState<OverrideTab>('headers');
  const [headerRows, setHeaderRows] = React.useState<CustomHeaderOverride[]>([]);
  const [bodyRows, setBodyRows] = React.useState<BodyOverrideDraft[]>([]);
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
    setTab('headers');
    setHeaderRows((target.headerOverrides ?? []).map((row) => ({ ...row })));
    setBodyRows((target.bodyOverrides ?? []).map(toBodyDraft));
    setSaving(false);
    setFormError(null);
  }, [target, open]);

  const headerOpOptions = React.useMemo(() => [
    { value: 'set' as const, label: t('plugins.accounts.custom.overridesModal.opSet') },
    { value: 'delete' as const, label: t('plugins.accounts.custom.overridesModal.opDelete') },
    { value: 'rename' as const, label: t('plugins.accounts.custom.overridesModal.opRename') },
    { value: 'copy' as const, label: t('plugins.accounts.custom.overridesModal.opCopy') },
  ], [t]);

  const bodyOpOptions = React.useMemo(() => [
    { value: 'set' as const, label: t('plugins.accounts.custom.overridesModal.opSet') },
    { value: 'set_if_absent' as const, label: t('plugins.accounts.custom.overridesModal.opSetIfAbsent') },
    { value: 'delete' as const, label: t('plugins.accounts.custom.overridesModal.opDelete') },
    { value: 'rename' as const, label: t('plugins.accounts.custom.overridesModal.opRename') },
    { value: 'copy' as const, label: t('plugins.accounts.custom.overridesModal.opCopy') },
    { value: 'array_append' as const, label: t('plugins.accounts.custom.overridesModal.opArrayAppend') },
    { value: 'array_prepend' as const, label: t('plugins.accounts.custom.overridesModal.opArrayPrepend') },
    { value: 'array_insert' as const, label: t('plugins.accounts.custom.overridesModal.opArrayInsert') },
    { value: 'array_remove' as const, label: t('plugins.accounts.custom.overridesModal.opArrayRemove') },
  ], [t]);

  const updateHeaderRow = (
    index: number,
    patch: Partial<CustomHeaderOverride>,
  ) => {
    setHeaderRows((current) => current.map((row, rowIndex) => (
      rowIndex === index ? { ...row, ...patch } : row
    )));
  };

  const updateBodyRow = (
    index: number,
    patch: Partial<BodyOverrideDraft>,
  ) => {
    setBodyRows((current) => current.map((row, rowIndex) => (
      rowIndex === index ? { ...row, ...patch } : row
    )));
  };

  const addHeaderPreset = (preset: string) => {
    setHeaderRows((current) => [...current, userAgentPresetToHeaderEntry(preset)]);
  };

  const handleSave = async () => {
    if (!target) {
      return;
    }

    const headerIncompleteIndex = headerRows.findIndex((row) => (
      !isBlankHeaderOverride(row) && !isMeaningfulHeaderOverride(row)
    ));
    if (headerIncompleteIndex !== -1) {
      setTab('headers');
      setFormError(t('plugins.accounts.custom.overridesModal.headerRowIncomplete', {
        index: headerIncompleteIndex + 1,
      }));
      return;
    }

    let bodyIncompleteIndex = -1;
    const bodyPayload: CustomBodyOverride[] = [];
    bodyRows.forEach((draft, index) => {
      if (isBlankBodyDraft(draft)) {
        return;
      }
      const payload = buildBodyOverride(draft);
      if (!isMeaningfulBodyOverride(payload)) {
        bodyIncompleteIndex = index;
        return;
      }
      bodyPayload.push(payload);
    });
    if (bodyIncompleteIndex !== -1) {
      setTab('body');
      setFormError(t('plugins.accounts.custom.overridesModal.bodyRowIncomplete', {
        index: bodyIncompleteIndex + 1,
      }));
      return;
    }

    setSaving(true);
    setFormError(null);
    try {
      const headerPayload = sanitizeHeaderOverrides(headerRows);
      if (target.kind === 'plugin') {
        const saved = await setPluginProviderOverrides(
          target.id,
          headerPayload,
          bodyPayload,
        );
        onSaved({
          kind: 'plugin',
          providerId: target.id,
          headerOverrides: saved.headerOverrides,
          bodyOverrides: saved.bodyOverrides,
        });
      } else {
        const saved = await updateCustomChannel({
          id: target.id,
          headerOverrides: headerPayload,
          bodyOverrides: bodyPayload,
        });
        onSaved({ kind: 'custom', channel: saved });
      }
      message.success(t('plugins.accounts.custom.overridesModal.saved'));
      onClose();
    } catch (error) {
      setFormError(t('plugins.accounts.custom.overridesModal.saveFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  const renderHeaderFields = (row: CustomHeaderOverride, index: number) => {
    if (row.op === 'set') {
      return (
        <>
          <Input
            value={row.name}
            onChange={(event) => updateHeaderRow(index, { name: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.headerNamePlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.headerName')}
            className={styles.overrideField}
          />
          <Input
            value={row.value}
            onChange={(event) => updateHeaderRow(index, { value: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.headerValuePlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.value')}
            className={styles.overrideField}
          />
        </>
      );
    }
    if (row.op === 'delete') {
      return (
        <Input
          value={row.name}
          onChange={(event) => updateHeaderRow(index, { name: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.headerNamePlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.headerName')}
          className={styles.overrideField}
        />
      );
    }
    return (
      <>
        <Input
          value={row.from}
          onChange={(event) => updateHeaderRow(index, { from: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.headerFromPlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.from')}
          className={styles.overrideField}
        />
        <Input
          value={row.to}
          onChange={(event) => updateHeaderRow(index, { to: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.headerToPlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.to')}
          className={styles.overrideField}
        />
      </>
    );
  };

  const renderBodyFields = (row: BodyOverrideDraft, index: number) => {
    if (
      row.op === 'set'
      || row.op === 'set_if_absent'
      || row.op === 'array_append'
      || row.op === 'array_prepend'
    ) {
      return (
        <>
          <Input
            value={row.path}
            onChange={(event) => updateBodyRow(index, { path: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.pathPlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.path')}
            className={styles.overrideField}
          />
          <Input
            value={row.valueText}
            onChange={(event) => updateBodyRow(index, { valueText: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.valuePlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.value')}
            className={styles.overrideField}
          />
        </>
      );
    }
    if (row.op === 'delete') {
      return (
        <Input
          value={row.path}
          onChange={(event) => updateBodyRow(index, { path: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.pathPlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.path')}
          className={styles.overrideField}
        />
      );
    }
    if (row.op === 'rename' || row.op === 'copy') {
      return (
        <>
          <Input
            value={row.from}
            onChange={(event) => updateBodyRow(index, { from: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.pathFromPlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.from')}
            className={styles.overrideField}
          />
          <Input
            value={row.to}
            onChange={(event) => updateBodyRow(index, { to: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.pathToPlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.to')}
            className={styles.overrideField}
          />
        </>
      );
    }
    if (row.op === 'array_insert') {
      return (
        <>
          <Input
            value={row.path}
            onChange={(event) => updateBodyRow(index, { path: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.pathPlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.path')}
            className={styles.overrideField}
          />
          <InputNumber
            min={0}
            value={row.index}
            onChange={(value) => updateBodyRow(index, { index: value })}
            aria-label={t('plugins.accounts.custom.overridesModal.index')}
            className={styles.overrideIndexInput}
          />
          <Input
            value={row.valueText}
            onChange={(event) => updateBodyRow(index, { valueText: event.target.value })}
            placeholder={t('plugins.accounts.custom.overridesModal.valuePlaceholder')}
            aria-label={t('plugins.accounts.custom.overridesModal.value')}
            className={styles.overrideField}
          />
        </>
      );
    }
    return (
      <>
        <Input
          value={row.path}
          onChange={(event) => updateBodyRow(index, { path: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.pathPlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.path')}
          className={styles.overrideField}
        />
        <Input
          value={row.matchPath}
          onChange={(event) => updateBodyRow(index, { matchPath: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.matchPathPlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.matchPath')}
          className={styles.overrideField}
        />
        <Input
          value={row.matchEq}
          onChange={(event) => updateBodyRow(index, { matchEq: event.target.value })}
          placeholder={t('plugins.accounts.custom.overridesModal.matchEqPlaceholder')}
          aria-label={t('plugins.accounts.custom.overridesModal.matchEq')}
          className={styles.overrideField}
        />
      </>
    );
  };

  const renderHeaderTab = () => (
    <div className={styles.overrideTabContent}>
      <div className={styles.overridePresetBar}>
        <span className={styles.formLabel}>
          {t('plugins.accounts.custom.overridesModal.headerPresets')}
        </span>
        <div className={styles.presetBar}>
          {HEADER_USER_AGENT_PRESETS.map((preset) => (
            <Tooltip key={preset} title={preset}>
              <button
                type="button"
                className={`${styles.presetChip} ${styles.presetChipLong}`}
                onClick={() => addHeaderPreset(preset)}
              >
                {preset}
              </button>
            </Tooltip>
          ))}
        </div>
        <span className={styles.sectionHint}>
          {t('plugins.accounts.custom.overridesModal.headerPresetHint')}
        </span>
      </div>

      {headerRows.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.custom.overridesModal.headerEmpty')}
        </div>
      ) : (
        <div className={styles.overrideList}>
          {headerRows.map((row, index) => (
            <div key={index} className={styles.overrideRow}>
              <Select
                value={row.op}
                options={headerOpOptions}
                popupMatchSelectWidth={false}
                onChange={(op) => updateHeaderRow(index, { op })}
                aria-label={t('plugins.accounts.custom.overridesModal.op')}
                className={styles.headerOpSelect}
              />
              {renderHeaderFields(row, index)}
              <Tooltip title={t('plugins.accounts.custom.overridesModal.deleteRow')}>
                <button
                  type="button"
                  className={`${styles.rowIconButton} ${styles.overrideRowDelete}`}
                  aria-label={t('plugins.accounts.custom.overridesModal.deleteRow')}
                  onClick={() => setHeaderRows((current) => current.filter(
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

      <div>
        <button
          type="button"
          className={styles.smallButton}
          onClick={() => setHeaderRows((current) => [...current, emptyHeaderRow()])}
        >
          <Plus size={13} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.overridesModal.headerAdd')}</span>
        </button>
      </div>
    </div>
  );

  const renderBodyTab = () => (
    <div className={styles.overrideTabContent}>
      {bodyRows.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.custom.overridesModal.bodyEmpty')}
        </div>
      ) : (
        <div className={styles.overrideList}>
          {bodyRows.map((row, index) => (
            <div key={index} className={styles.overrideRow}>
              <Select
                value={row.op}
                options={bodyOpOptions}
                popupMatchSelectWidth={false}
                onChange={(op) => updateBodyRow(index, { op })}
                aria-label={t('plugins.accounts.custom.overridesModal.op')}
                className={styles.bodyOpSelect}
              />
              {renderBodyFields(row, index)}
              <Tooltip title={t('plugins.accounts.custom.overridesModal.deleteRow')}>
                <button
                  type="button"
                  className={`${styles.rowIconButton} ${styles.overrideRowDelete}`}
                  aria-label={t('plugins.accounts.custom.overridesModal.deleteRow')}
                  onClick={() => setBodyRows((current) => current.filter(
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

      <span className={styles.sectionHint}>
        {t('plugins.accounts.custom.overridesModal.bodyValueHint')}
      </span>

      <div>
        <button
          type="button"
          className={styles.smallButton}
          onClick={() => setBodyRows((current) => [...current, emptyBodyRow()])}
        >
          <Plus size={13} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.overridesModal.bodyAdd')}</span>
        </button>
      </div>
    </div>
  );

  return (
    <Modal
      open={open && Boolean(target)}
      title={target
        ? t('plugins.accounts.custom.overridesModal.title', { name: target.name })
        : ''}
      width="min(960px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        {target?.kind === 'plugin' ? (
          <InlineNotice
            type="info"
            title={t('plugins.accounts.custom.overridesModal.pluginNotice')}
          />
        ) : null}

        <SegmentedTabs<OverrideTab>
          role="tablist"
          ariaLabel={t('plugins.accounts.custom.overridesModal.title', {
            name: target?.name ?? '',
          })}
          value={tab}
          options={[
            {
              value: 'headers',
              label: t('plugins.accounts.custom.overridesModal.tabHeaders'),
            },
            {
              value: 'body',
              label: t('plugins.accounts.custom.overridesModal.tabBody'),
            },
          ]}
          onChange={setTab}
        />

        {tab === 'headers' ? renderHeaderTab() : renderBodyTab()}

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
                ? t('plugins.accounts.custom.overridesModal.saving')
                : t('plugins.accounts.custom.overridesModal.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelOverrideModal;
