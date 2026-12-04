import React from 'react';
import { Input, Modal, Select, Spin } from 'antd';
import { RotateCcw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  previewPersonaRewrite,
  type PersonaAppendPosition,
  type PersonaMode,
  type PersonaPreviewResult,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  personaAppendPositionLabel,
  personaModeLabel,
  personaPreviewSampleText,
  type PersonaPreviewProtocol,
} from '../utils/personaHelpers';
import styles from './PersonaModals.module.less';

interface PersonaPreviewModalProps {
  open: boolean;
  personaName: string;
  body: string;
  defaultMode: PersonaMode;
  defaultAppendPosition: PersonaAppendPosition;
  onClose: () => void;
}

const PREVIEW_DEBOUNCE_MS = 300;

const PERSONA_MODES: PersonaMode[] = ['replace', 'strict', 'append', 'off'];

const PersonaPreviewModal: React.FC<PersonaPreviewModalProps> = ({
  open,
  personaName,
  body,
  defaultMode,
  defaultAppendPosition,
  onClose,
}) => {
  const { t } = useTranslation();

  const [protocol, setProtocol] = React.useState<PersonaPreviewProtocol>('anthropic');
  const [mode, setMode] = React.useState<PersonaMode>(defaultMode);
  const [appendPosition, setAppendPosition] = React.useState<PersonaAppendPosition>(
    defaultAppendPosition,
  );
  const [sampleText, setSampleText] = React.useState(personaPreviewSampleText('anthropic'));
  const [result, setResult] = React.useState<PersonaPreviewResult | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  const requestSeqRef = React.useRef(0);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setProtocol('anthropic');
    setSampleText(personaPreviewSampleText('anthropic'));
    setMode(defaultMode);
    setAppendPosition(defaultAppendPosition);
    setResult(null);
    setError(null);
    setLoading(false);
  }, [defaultAppendPosition, defaultMode, open]);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;

    const trimmedBody = body.trim();
    if (!trimmedBody) {
      setLoading(false);
      setResult(null);
      setError(t('plugins.personas.editor.bodyRequired'));
      return;
    }

    let sampleBody: unknown;
    try {
      sampleBody = JSON.parse(sampleText);
    } catch {
      setLoading(false);
      setResult(null);
      setError(t('plugins.personas.preview.invalidJson'));
      return;
    }
    if (!sampleBody || typeof sampleBody !== 'object' || Array.isArray(sampleBody)) {
      setLoading(false);
      setResult(null);
      setError(t('plugins.personas.preview.invalidJson'));
      return;
    }

    setLoading(true);
    setError(null);
    const timer = window.setTimeout(() => {
      previewPersonaRewrite({
        protocol,
        sampleBody,
        body: trimmedBody,
        mode,
        appendPosition,
      })
        .then((next) => {
          if (requestSeqRef.current === seq) {
            setResult(next);
          }
        })
        .catch((nextError) => {
          if (requestSeqRef.current === seq) {
            setResult(null);
            setError(t('plugins.personas.preview.previewFailed', {
              error: formatPluginError(nextError),
            }));
          }
        })
        .finally(() => {
          if (requestSeqRef.current === seq) {
            setLoading(false);
          }
        });
    }, PREVIEW_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [appendPosition, body, mode, open, protocol, sampleText, t]);

  const handleProtocolChange = (next: PersonaPreviewProtocol) => {
    setProtocol(next);
    setSampleText(personaPreviewSampleText(next));
    setResult(null);
    setError(null);
  };

  const renderPane = (title: string, content: unknown) => (
    <div className={styles.previewPane}>
      <div className={styles.previewPaneHeader}>
        <span className={styles.previewPaneTitle}>{title}</span>
      </div>
      <pre className={styles.previewPre}>
        {content === null || content === undefined
          ? t('plugins.personas.preview.noResult')
          : JSON.stringify(content, null, 2)}
      </pre>
    </div>
  );

  return (
    <Modal
      open={open}
      title={t('plugins.personas.preview.title', { name: personaName })}
      width={960}
      footer={null}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.previewToolbar}>
          <div className={styles.previewControls}>
            <span className={styles.fieldLabel}>
              {t('plugins.personas.preview.protocolLabel')}
            </span>
            <Select<PersonaPreviewProtocol>
              className={styles.previewSelect}
              value={protocol}
              options={[
                { value: 'anthropic', label: t('plugins.personas.preview.protocols.anthropic') },
                {
                  value: 'openai_chat',
                  label: t('plugins.personas.preview.protocols.openaiChat'),
                },
                {
                  value: 'openai_responses',
                  label: t('plugins.personas.preview.protocols.openaiResponses'),
                },
                { value: 'gemini', label: t('plugins.personas.preview.protocols.gemini') },
              ]}
              onChange={handleProtocolChange}
            />
          </div>
          <div className={styles.previewControls}>
            <span className={styles.fieldLabel}>
              {t('plugins.personas.preview.modeLabel')}
            </span>
            <Select<PersonaMode>
              className={styles.previewSelect}
              value={mode}
              options={PERSONA_MODES.map((item) => ({
                value: item,
                label: personaModeLabel(item, t),
              }))}
              onChange={setMode}
            />
          </div>
          <div className={styles.previewControls}>
            <span className={styles.fieldLabel}>
              {t('plugins.personas.preview.appendPositionLabel')}
            </span>
            <Select<PersonaAppendPosition>
              className={styles.previewSelect}
              value={appendPosition}
              disabled={mode !== 'append'}
              options={(['prepend', 'append'] as PersonaAppendPosition[]).map((position) => ({
                value: position,
                label: personaAppendPositionLabel(position, t),
              }))}
              onChange={setAppendPosition}
            />
          </div>
          <button
            type="button"
            className={styles.textButton}
            onClick={() => setSampleText(personaPreviewSampleText(protocol))}
          >
            <RotateCcw size={13} aria-hidden="true" />
            <span>{t('plugins.personas.preview.useBuiltinSample')}</span>
          </button>
          {loading ? (
            <span className={styles.loadingRow}>
              <Spin size="small" />
            </span>
          ) : null}
        </div>

        <label className={styles.fieldGroup}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.preview.sampleLabel')}
          </span>
          <Input.TextArea
            value={sampleText}
            spellCheck={false}
            className={styles.previewEditor}
            onChange={(event) => setSampleText(event.target.value)}
          />
        </label>

        {error ? <div className={styles.formError}>{error}</div> : null}

        {result ? (
          <div className={styles.previewMetaRow}>
            <span
              className={result.changed ? styles.changedBadge : styles.unchangedBadge}
            >
              {result.changed
                ? t('plugins.personas.preview.changed')
                : t('plugins.personas.preview.unchanged')}
            </span>
            <span className={styles.previewCharDelta}>
              {t('plugins.personas.preview.charDelta', {
                before: result.beforeChars,
                after: result.afterChars,
              })}
            </span>
          </div>
        ) : null}

        <div className={styles.previewSplit}>
          {renderPane(t('plugins.personas.preview.beforeTitle'), result?.beforeBody ?? null)}
          {renderPane(t('plugins.personas.preview.afterTitle'), result?.afterBody ?? null)}
        </div>

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            onClick={onClose}
          >
            {t('plugins.personas.preview.close')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default PersonaPreviewModal;
