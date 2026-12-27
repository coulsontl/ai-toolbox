import React from 'react';
import { Input, Modal } from '@/ui';
import { FileCode2, Loader2, Upload, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  importTaskScript,
  parseTaskScript,
  type PluginTaskScript,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './TaskScriptImportModal.module.less';

interface TaskScriptImportModalProps {
  open: boolean;
  onClose: () => void;
  onImported: (script: PluginTaskScript) => void;
}

type ImportMode = 'file' | 'paste';

const PARSE_DEBOUNCE_MS = 450;

/** Lightweight `.task.js` import dialog: pick a local file or paste the code. */
const TaskScriptImportModal: React.FC<TaskScriptImportModalProps> = ({
  open,
  onClose,
  onImported,
}) => {
  const { t } = useTranslation();
  const fileInputRef = React.useRef<HTMLInputElement | null>(null);
  const parseSequenceRef = React.useRef(0);
  const debounceRef = React.useRef<number | null>(null);

  const [mode, setMode] = React.useState<ImportMode>('file');
  const [rawText, setRawText] = React.useState('');
  const [fileName, setFileName] = React.useState('');
  const [parsed, setParsed] = React.useState<PluginTaskScript | null>(null);
  const [parsing, setParsing] = React.useState(false);
  const [parseError, setParseError] = React.useState<string | null>(null);
  const [importing, setImporting] = React.useState(false);
  const [importError, setImportError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) return;
    setMode('file');
    setRawText('');
    setFileName('');
    setParsed(null);
    setParsing(false);
    setParseError(null);
    setImporting(false);
    setImportError(null);
  }, [open]);

  React.useEffect(() => {
    if (!open) return undefined;
    if (debounceRef.current !== null) {
      window.clearTimeout(debounceRef.current);
      debounceRef.current = null;
    }
    const text = rawText.trim();
    if (!text) {
      parseSequenceRef.current += 1;
      setParsed(null);
      setParsing(false);
      setParseError(null);
      return undefined;
    }
    const sequence = parseSequenceRef.current + 1;
    parseSequenceRef.current = sequence;
    setParsing(true);
    setParseError(null);
    const timer = window.setTimeout(() => {
      debounceRef.current = null;
      void parseTaskScript(rawText)
        .then((result) => {
          if (parseSequenceRef.current !== sequence) return;
          setParsed(result.script);
          setParseError(null);
        })
        .catch((error) => {
          if (parseSequenceRef.current !== sequence) return;
          setParsed(null);
          setParseError(formatPluginError(error));
        })
        .finally(() => {
          if (parseSequenceRef.current === sequence) setParsing(false);
        });
    }, PARSE_DEBOUNCE_MS);
    debounceRef.current = timer;
    return () => {
      window.clearTimeout(timer);
      if (debounceRef.current === timer) debounceRef.current = null;
    };
  }, [open, rawText]);

  const handleChooseFile = () => {
    fileInputRef.current?.click();
  };

  const handleFileChange = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    try {
      const text = await file.text();
      setFileName(file.name);
      setRawText(text);
      setImportError(null);
    } catch (error) {
      setImportError(t('plugins.tasks.import.fileReadFailed', {
        error: formatPluginError(error),
      }));
    }
  };

  const canImport = Boolean(rawText.trim())
    && Boolean(parsed)
    && !parsing
    && !parseError
    && !importing;

  const handleImport = async () => {
    if (!canImport) return;
    setImporting(true);
    setImportError(null);
    try {
      const imported = await importTaskScript(rawText);
      onImported(imported);
    } catch (error) {
      setImportError(t('plugins.tasks.import.importFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setImporting(false);
    }
  };

  const handleClose = () => {
    if (!importing) onClose();
  };

  return (
    <Modal
      open={open}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      title={t('plugins.tasks.import.title')}
      onCancel={handleClose}
      rootClassName={styles.modalRoot}
      closable={!importing}
      mask={{ closable: !importing }}
      destroyOnHidden
      footer={(
        <div className={styles.footerBar}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={importing}
            onClick={handleClose}
          >
            <X size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.import.cancel')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={!canImport}
            onClick={() => void handleImport()}
          >
            {importing ? (
              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            ) : (
              <Upload size={14} aria-hidden="true" />
            )}
            <span>{importing
              ? t('plugins.tasks.import.importing')
              : t('plugins.tasks.import.submit')}</span>
          </button>
        </div>
      )}
      styles={{ body: { display: 'flex', flexDirection: 'column', gap: 12 } }}
    >
      <div className={styles.content}>
        <p className={styles.description}>{t('plugins.tasks.import.description')}</p>
        <SegmentedTabs<ImportMode>
          block
          value={mode}
          ariaLabel={t('plugins.tasks.import.title')}
          options={[
            { value: 'file', label: t('plugins.tasks.import.modeFile') },
            { value: 'paste', label: t('plugins.tasks.import.modePaste') },
          ]}
          onChange={setMode}
        />

        {mode === 'file' ? (
          <div className={styles.fileBox}>
            <span className={styles.fileIcon} aria-hidden="true">
              <FileCode2 size={22} />
            </span>
            <div className={styles.fileText}>
              <span className={styles.fileTitle}>
                {fileName || t('plugins.tasks.import.chooseFile')}
              </span>
              <span className={styles.fileHint}>{t('plugins.tasks.import.fileHint')}</span>
            </div>
            <button type="button" className={styles.actionButton} onClick={handleChooseFile}>
              <Upload size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.import.browse')}</span>
            </button>
          </div>
        ) : (
          <Input.TextArea
            className={styles.pasteArea}
            rows={9}
            value={rawText}
            placeholder={t('plugins.tasks.import.pastePlaceholder')}
            onChange={(event) => setRawText(event.target.value)}
          />
        )}

        {importError ? <InlineNotice type="error" title={importError} /> : null}

        <section className={styles.previewCard}>
          <div className={styles.previewHeader}>
            <span className={styles.previewTitle}>{t('plugins.tasks.import.previewTitle')}</span>
            {parsing ? (
              <span className={styles.previewMeta}>
                <Loader2 size={12} className={styles.spin} aria-hidden="true" />
                <span>{t('plugins.tasks.import.parsing')}</span>
              </span>
            ) : null}
          </div>
          {parseError ? <InlineNotice type="error" title={parseError} /> : null}
          {parsed && !parseError ? (
            <>
              <div className={styles.previewGrid}>
                <div className={styles.previewRow}>
                  <span className={styles.previewLabel}>{t('plugins.tasks.import.name')}</span>
                  <span className={styles.previewValue}>{parsed.name}</span>
                </div>
                <div className={styles.previewRow}>
                  <span className={styles.previewLabel}>{t('plugins.tasks.import.id')}</span>
                  <span className={`${styles.previewValue} ${styles.previewMono}`}>{parsed.id}</span>
                </div>
                <div className={styles.previewRow}>
                  <span className={styles.previewLabel}>{t('plugins.tasks.import.version')}</span>
                  <span className={styles.previewValue}>{parsed.version || '0.1.0'}</span>
                </div>
                <div className={styles.previewRow}>
                  <span className={styles.previewLabel}>{t('plugins.tasks.import.notify')}</span>
                  <span className={styles.previewValue}>
                    {parsed.declaresNotify
                      ? t('plugins.tasks.import.notifyYes')
                      : t('plugins.tasks.import.notifyNo')}
                  </span>
                </div>
                <div className={styles.previewRow}>
                  <span className={styles.previewLabel}>{t('plugins.tasks.import.captcha')}</span>
                  <span className={styles.previewValue}>
                    {parsed.declaresCaptcha
                      ? t('plugins.tasks.import.captchaYes')
                      : t('plugins.tasks.import.captchaNo')}
                  </span>
                </div>
                <div className={styles.previewRow}>
                  <span className={styles.previewLabel}>{t('plugins.tasks.import.domains')}</span>
                  <div className={styles.domainList}>
                    {(parsed.domains ?? []).length === 0 ? (
                      <span className={styles.previewValue}>
                        {t('plugins.tasks.import.noDomains')}
                      </span>
                    ) : (parsed.domains ?? []).map((domain) => (
                      <span className={styles.domainPill} key={domain}>{domain}</span>
                    ))}
                  </div>
                </div>
              </div>
              <div className={styles.previewCounts}>
                <span className={styles.countPill}>
                  {t('plugins.tasks.import.fieldsCount', { count: (parsed.fields ?? []).length })}
                </span>
                <span className={styles.countPill}>
                  {t('plugins.tasks.import.actionsCount', { count: (parsed.actions ?? []).length })}
                </span>
              </div>
            </>
          ) : null}
          {!parsed && !parsing && !parseError ? (
            <div className={styles.emptyHint}>{t('plugins.tasks.import.previewEmpty')}</div>
          ) : null}
        </section>
      </div>
      <input
        ref={fileInputRef}
        type="file"
        accept=".js,.mjs,.cjs,text/javascript,application/javascript"
        className={styles.hiddenInput}
        onChange={(event) => void handleFileChange(event)}
      />
    </Modal>
  );
};

export default TaskScriptImportModal;
