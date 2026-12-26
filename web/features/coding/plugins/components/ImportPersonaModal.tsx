import React from 'react';
import { Checkbox, Input, Modal, Spin } from '@/ui';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { Download, FileText, FolderOpen, GitBranch, Upload } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  DEFAULT_PERSONA_GITHUB_REPO,
  detectAgentPurgePersonas,
  importPersonas,
  type AgentPurgeDetection,
  type PersonaImportInput,
  type PersonaImportResult,
  type PersonaSettings,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import {
  parsePersonaFrontmatter,
  sanitizePersonaId,
} from '../utils/personaHelpers';
import styles from './PersonaModals.module.less';

interface ImportPersonaModalProps {
  open: boolean;
  settings: PersonaSettings | null;
  onClose: () => void;
  onImported: (result: PersonaImportResult) => void;
}

type ImportTab = 'github' | 'local' | 'markdown';

const ImportPersonaModal: React.FC<ImportPersonaModalProps> = ({
  open,
  settings,
  onClose,
  onImported,
}) => {
  const { t } = useTranslation();

  const [activeTab, setActiveTab] = React.useState<ImportTab>('github');
  const [overwrite, setOverwrite] = React.useState(true);
  const [importing, setImporting] = React.useState(false);
  const [result, setResult] = React.useState<PersonaImportResult | null>(null);
  const [error, setError] = React.useState<string | null>(null);

  const [repoSource, setRepoSource] = React.useState(DEFAULT_PERSONA_GITHUB_REPO);
  const [mirror, setMirror] = React.useState('');

  const [dirPath, setDirPath] = React.useState('');
  const [detection, setDetection] = React.useState<AgentPurgeDetection | null>(null);
  const [detecting, setDetecting] = React.useState(false);

  const [markdownText, setMarkdownText] = React.useState('');
  const [markdownId, setMarkdownId] = React.useState('');
  const [markdownName, setMarkdownName] = React.useState('');
  const [markdownDescription, setMarkdownDescription] = React.useState('');
  const [loadedFileName, setLoadedFileName] = React.useState('');

  const fileInputRef = React.useRef<HTMLInputElement>(null);
  const initializedRef = React.useRef(false);
  // Stored mirror at open time: an empty input only means "clear it" when the
  // user actually started from a non-empty value. Otherwise the URL's own
  // mirror prefix must stay untouched.
  const initialMirrorRef = React.useRef('');

  React.useEffect(() => {
    if (!open) {
      initializedRef.current = false;
      return;
    }
    // Reset only on the open transition: an import may persist a new mirror,
    // and the resulting settings refresh must not wipe the result panel.
    if (initializedRef.current) {
      return;
    }
    initializedRef.current = true;
    setResult(null);
    setError(null);
    setImporting(false);
    const storedMirror = settings?.githubMirror ?? '';
    initialMirrorRef.current = storedMirror;
    setMirror(storedMirror);

    let disposed = false;
    setDetecting(true);
    detectAgentPurgePersonas()
      .then((next) => {
        if (!disposed) {
          setDetection(next);
        }
      })
      .catch(() => {
        if (!disposed) {
          setDetection(null);
        }
      })
      .finally(() => {
        if (!disposed) {
          setDetecting(false);
        }
      });
    return () => {
      disposed = true;
    };
  }, [open, settings?.githubMirror]);

  const runImport = async (input: PersonaImportInput) => {
    if (importing) {
      return;
    }
    setImporting(true);
    setError(null);
    try {
      const next = await importPersonas({ ...input, overwrite });
      setResult(next);
      onImported(next);
    } catch (importError) {
      setError(t('plugins.personas.import.importFailed', {
        error: formatPluginError(importError),
      }));
    } finally {
      setImporting(false);
    }
  };

  const handleGithubImport = () => {
    const trimmedMirror = mirror.trim();
    const storedMirror = initialMirrorRef.current.trim();
    const input: PersonaImportInput = {
      kind: 'github',
      source: repoSource.trim(),
      overwrite,
    };
    if (trimmedMirror) {
      input.mirror = trimmedMirror;
    } else if (storedMirror) {
      // The user emptied a previously stored mirror: clear it explicitly
      // instead of sending an empty string, which the backend reads as
      // "keep the current value" for older commands.
      input.clearMirror = true;
    }
    // Starting from empty and staying empty sends neither field, so a mirror
    // embedded in the repository URL is preserved.
    void runImport(input);
  };

  const handleLocalImport = () => {
    const path = dirPath.trim();
    if (!path) {
      setError(t('plugins.personas.import.selectSource'));
      return;
    }
    void runImport({ kind: 'local_dir', dirPath: path, overwrite });
  };

  const handleAgentPurgeImport = () => {
    void runImport({ kind: 'agent_purge', dirPath: '', overwrite });
  };

  const handlePickDirectory = async () => {
    try {
      const selected = await openDialog({ directory: true, multiple: false });
      if (typeof selected === 'string') {
        setDirPath(selected);
        setError(null);
      }
    } catch {
      // The dialog bridge is unavailable in a browser preview; typing works too.
    }
  };

  const handlePickFile = () => {
    fileInputRef.current?.click();
  };

  const handleFileChange = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) {
      return;
    }
    const raw = await file.text();
    const parsed = parsePersonaFrontmatter(raw);
    const stem = file.name.replace(/\.(md|markdown|txt)$/i, '');
    // Keep the raw document (frontmatter included) so `order` / `harness` /
    // `model` reach the backend importer instead of being stripped here.
    setMarkdownText(raw);
    setMarkdownId(parsed.id || sanitizePersonaId(stem));
    setMarkdownName(parsed.name || stem);
    setMarkdownDescription(parsed.description);
    setLoadedFileName(file.name);
    setError(null);
  };

  const handleMarkdownImport = () => {
    const raw = markdownText.trim();
    if (!raw) {
      setError(t('plugins.personas.editor.bodyRequired'));
      return;
    }
    void runImport({
      kind: 'markdown',
      id: markdownId.trim() || null,
      name: markdownName.trim() || null,
      description: markdownDescription.trim() || null,
      rawMarkdown: raw,
      overwrite,
    });
  };

  const importButton = (
    label: string,
    icon: React.ReactNode,
    onClick: () => void,
    disabled = false,
  ) => (
    <div className={styles.importActions}>
      <button
        type="button"
        className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
        disabled={importing || disabled}
        onClick={onClick}
      >
        {icon}
        <span>{importing ? t('plugins.personas.import.importing') : label}</span>
      </button>
    </div>
  );

  const renderResult = () => {
    if (!result) {
      return null;
    }
    const created = result.imported.filter((entry) => entry.action === 'created').length;
    const updated = result.imported.length - created;
    const hasEntries = result.imported.length > 0
      || result.skipped.length > 0
      || result.errors.length > 0;
    return (
      <div className={styles.importResult}>
        <div className={styles.resultSummary}>
          <span className={styles.sectionTitle}>
            {t('plugins.personas.import.resultTitle')}
          </span>
          <span className={styles.resultSummaryText}>
            {t('plugins.personas.import.resultSummary', {
              created,
              updated,
              skipped: result.skipped.length,
              failed: result.errors.length,
            })}
          </span>
        </div>
        {!hasEntries ? (
          <span className={styles.emptyText}>{t('plugins.personas.import.resultEmpty')}</span>
        ) : null}
        {result.imported.map((entry) => (
          <div key={`${entry.id}-${entry.action}`} className={styles.resultRow}>
            <span className={
              entry.action === 'created' ? styles.resultCreated : styles.resultUpdated
            }>
              {entry.action === 'created'
                ? t('plugins.personas.import.resultCreated')
                : t('plugins.personas.import.resultUpdated')}
            </span>
            <span className={styles.resultName}>{entry.name}</span>
            <code className={styles.resultMeta}>{entry.id}</code>
          </div>
        ))}
        {result.skipped.map((entry, index) => (
          <div
            key={`skip-${entry.file ?? entry.id ?? index}`}
            className={styles.resultRow}
          >
            <span className={styles.resultSkipped}>
              {t('plugins.personas.import.resultSkipped')}
            </span>
            <span className={styles.resultName}>{entry.name || entry.file || entry.id}</span>
            <span className={styles.resultMeta}>{entry.reason}</span>
          </div>
        ))}
        {result.errors.map((entry, index) => (
          <div key={`error-${entry.file ?? index}`} className={styles.resultRow}>
            <span className={styles.resultFailed}>
              {t('plugins.personas.import.resultFailed')}
            </span>
            <span className={styles.resultName}>{entry.file || '—'}</span>
            <span className={styles.resultError}>{entry.error}</span>
          </div>
        ))}
      </div>
    );
  };

  const githubTab = (
    <div className={styles.tabBody}>
      <p className={styles.sectionHint}>{t('plugins.personas.import.githubHint')}</p>
      <div className={styles.presetRow}>
        <span className={styles.presetLabel}>
          {t('plugins.personas.import.githubPreset')}
        </span>
        <button
          type="button"
          className={styles.presetPill}
          onClick={() => setRepoSource(DEFAULT_PERSONA_GITHUB_REPO)}
        >
          <GitBranch size={13} aria-hidden="true" />
          <span>{DEFAULT_PERSONA_GITHUB_REPO}</span>
        </button>
      </div>
      <div className={styles.fieldRow}>
        <span className={styles.fieldLabel}>
          {t('plugins.personas.import.githubSourceLabel')}
        </span>
        <div className={styles.controlStack}>
          <Input
            value={repoSource}
            placeholder={t('plugins.personas.import.githubSourcePlaceholder')}
            onChange={(event) => setRepoSource(event.target.value)}
          />
        </div>
      </div>
      <div className={styles.fieldRow}>
        <span className={styles.fieldLabel}>
          {t('plugins.personas.import.mirrorLabel')}
        </span>
        <div className={styles.controlStack}>
          <Input
            value={mirror}
            placeholder={t('plugins.personas.import.mirrorPlaceholder')}
            onChange={(event) => setMirror(event.target.value)}
          />
          <span className={styles.sectionHint}>
            {t('plugins.personas.import.mirrorHint')}
          </span>
        </div>
      </div>
      <Checkbox
        checked={overwrite}
        onChange={(event) => setOverwrite(event.target.checked)}
      >
        {t('plugins.personas.import.overwrite')}
      </Checkbox>
      {importButton(
        t('plugins.personas.import.importGithub'),
        <Download size={15} aria-hidden="true" />,
        handleGithubImport,
      )}
    </div>
  );

  const localTab = (
    <div className={styles.tabBody}>
      <p className={styles.sectionHint}>{t('plugins.personas.import.localHint')}</p>
      {detecting ? (
        <div className={styles.loadingRow}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : null}
      {!detecting && detection?.exists && detection.count > 0 ? (
        <div className={styles.agentPurgeBar}>
          <div className={styles.agentPurgeText}>
            <span className={styles.agentPurgeTitle}>
              {t('plugins.personas.import.agentPurgeFound')}
            </span>
            <code className={styles.agentPurgePath}>
              {t('plugins.personas.import.agentPurgeCount', {
                path: detection.path,
                count: detection.count,
              })}
            </code>
          </div>
          <button
            type="button"
            className={styles.actionButton}
            disabled={importing}
            onClick={handleAgentPurgeImport}
          >
            <Download size={15} aria-hidden="true" />
            <span>{t('plugins.personas.import.agentPurgeImport')}</span>
          </button>
        </div>
      ) : null}
      {!detecting && (!detection?.exists || detection.count === 0) ? (
        <p className={styles.sectionHint}>
          {detection?.exists
            ? t('plugins.personas.import.agentPurgeEmpty')
            : t('plugins.personas.import.agentPurgeMissing')}
        </p>
      ) : null}
      <div className={styles.fieldRow}>
        <span className={styles.fieldLabel}>
          {t('plugins.personas.import.dirLabel')}
        </span>
        <div className={styles.controlStack}>
          <div className={styles.inlineControl}>
            <Input
              value={dirPath}
              placeholder={t('plugins.personas.import.dirPlaceholder')}
              onChange={(event) => setDirPath(event.target.value)}
            />
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => void handlePickDirectory()}
            >
              <FolderOpen size={15} aria-hidden="true" />
              <span>{t('plugins.personas.import.chooseDir')}</span>
            </button>
          </div>
        </div>
      </div>
      <Checkbox
        checked={overwrite}
        onChange={(event) => setOverwrite(event.target.checked)}
      >
        {t('plugins.personas.import.overwrite')}
      </Checkbox>
      {importButton(
        t('plugins.personas.import.importLocal'),
        <FolderOpen size={15} aria-hidden="true" />,
        handleLocalImport,
      )}
    </div>
  );

  const markdownTab = (
    <div className={styles.tabBody}>
      <p className={styles.sectionHint}>{t('plugins.personas.import.markdownHint')}</p>
      <input
        ref={fileInputRef}
        type="file"
        accept=".md,.markdown,.txt,text/markdown,text/plain"
        className={styles.hiddenFileInput}
        onChange={(event) => void handleFileChange(event)}
      />
      <div className={styles.fileRow}>
        <button
          type="button"
          className={styles.actionButton}
          onClick={handlePickFile}
        >
          <Upload size={15} aria-hidden="true" />
          <span>{t('plugins.personas.import.chooseFile')}</span>
        </button>
        {loadedFileName ? (
          <span className={styles.fileName}>
            <FileText size={13} aria-hidden="true" />
            {t('plugins.personas.import.fileName', { name: loadedFileName })}
          </span>
        ) : null}
      </div>
      <div className={styles.fieldGrid}>
        <label className={styles.fieldGroup}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.import.idLabel')}
          </span>
          <Input
            value={markdownId}
            autoComplete="off"
            spellCheck={false}
            onChange={(event) => setMarkdownId(event.target.value)}
          />
        </label>
        <label className={styles.fieldGroup}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.import.nameLabel')}
          </span>
          <Input
            value={markdownName}
            autoComplete="off"
            onChange={(event) => setMarkdownName(event.target.value)}
          />
        </label>
        <label className={styles.fieldGroup}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.import.descriptionLabel')}
          </span>
          <Input
            value={markdownDescription}
            autoComplete="off"
            onChange={(event) => setMarkdownDescription(event.target.value)}
          />
        </label>
      </div>
      <label className={styles.fieldGroup}>
        <span className={styles.fieldLabel}>
          {t('plugins.personas.import.bodyLabel')}
        </span>
        <Input.TextArea
          value={markdownText}
          spellCheck={false}
          placeholder={t('plugins.personas.import.bodyPlaceholder')}
          className={styles.markdownEditor}
          onChange={(event) => {
            const nextValue = event.target.value;
            setMarkdownText(nextValue);
            if (nextValue.trimStart().startsWith('---')) {
              const parsed = parsePersonaFrontmatter(nextValue);
              if (parsed.hasFrontmatter) {
                if (!markdownId.trim() && parsed.id) {
                  setMarkdownId(parsed.id);
                }
                if (!markdownName.trim() && parsed.name) {
                  setMarkdownName(parsed.name);
                }
                if (!markdownDescription.trim() && parsed.description) {
                  setMarkdownDescription(parsed.description);
                }
              }
            }
          }}
        />
      </label>
      <Checkbox
        checked={overwrite}
        onChange={(event) => setOverwrite(event.target.checked)}
      >
        {t('plugins.personas.import.overwrite')}
      </Checkbox>
      {importButton(
        t('plugins.personas.import.importMarkdown'),
        <FileText size={15} aria-hidden="true" />,
        handleMarkdownImport,
      )}
    </div>
  );

  return (
    <Modal
      open={open}
      title={t('plugins.personas.import.title')}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      footer={null}
      onCancel={importing ? undefined : onClose}
      mask={{ closable: !importing }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <SegmentedTabs<ImportTab>
          role="tablist"
          ariaLabel={t('plugins.personas.import.title')}
          value={activeTab}
          options={[
            { value: 'github', label: t('plugins.personas.import.tabs.github') },
            { value: 'local', label: t('plugins.personas.import.tabs.local') },
            { value: 'markdown', label: t('plugins.personas.import.tabs.markdown') },
          ]}
          onChange={(nextTab) => {
            setActiveTab(nextTab);
            setError(null);
          }}
        />

        {activeTab === 'github' ? githubTab : activeTab === 'local' ? localTab : markdownTab}

        {error ? <div className={styles.formError}>{error}</div> : null}
        {renderResult()}

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={importing}
            onClick={onClose}
          >
            {t('plugins.personas.import.close')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ImportPersonaModal;
