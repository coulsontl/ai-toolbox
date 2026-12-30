import React from 'react';
import { Drawer, Input, InputNumber, Tooltip } from '@/ui';
import {
  Check,
  ChevronRight,
  Eye,
  Save,
  Send,
  Trash2,
  TriangleAlert,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import MarkdownEditor from '@/components/common/MarkdownEditor';
import type { PersonaRecord } from '@/services';
import {
  formatGlobListInput,
  type PersonaFrontmatter,
} from '../utils/personaHelpers';
import styles from './PluginPersonasView.module.less';

export interface PersonaDraft {
  id: string;
  name: string;
  description: string;
  body: string;
  source: string;
  sortOrder: number | null;
  /** Comma-separated tool globs; kept as text so commas can be typed freely. */
  harnessText: string;
  /** Comma-separated model globs; kept as text for the same reason. */
  modelText: string;
  /** Unknown frontmatter keys, passed through untouched on save. */
  extraMeta: Record<string, unknown> | null;
  createdAt: string;
  updatedAt: string;
}

export const EMPTY_PERSONA_DRAFT: PersonaDraft = {
  id: '',
  name: '',
  description: '',
  body: '',
  source: '',
  sortOrder: null,
  harnessText: '',
  modelText: '',
  extraMeta: null,
  createdAt: '',
  updatedAt: '',
};

export const personaDraftFromRecord = (record: PersonaRecord): PersonaDraft => ({
  id: record.id,
  name: record.name,
  description: record.description,
  body: record.body,
  source: record.source,
  sortOrder: record.sortOrder ?? null,
  harnessText: formatGlobListInput(record.harness),
  modelText: formatGlobListInput(record.model),
  extraMeta: record.extraMeta ?? null,
  createdAt: record.createdAt,
  updatedAt: record.updatedAt,
});

interface PersonaEditorDrawerProps {
  open: boolean;
  isNew: boolean;
  dirty: boolean;
  draft: PersonaDraft;
  saving: boolean;
  deleting: boolean;
  personaCount: number;
  selectedRecord: PersonaRecord | null;
  selectedId: string | null;
  advancedOpen: boolean;
  frontmatterHint: PersonaFrontmatter | null;
  formError: string | null;
  onClose: () => void;
  onForceClose?: () => void;
  onDelete: () => void;
  onPush: () => void;
  onPreview: () => void;
  onSave: (activate: boolean) => void;
  onDraftChange: React.Dispatch<React.SetStateAction<PersonaDraft>>;
  onAdvancedOpenChange: (open: boolean) => void;
  onBodyChange: (value: string) => void;
  onApplyFrontmatter: () => void;
  onIgnoreFrontmatter: () => void;
}

/**
 * Right-hand persona editor.
 *
 * The component owns only presentation; all persistence and dirty-state
 * decisions stay in `PluginPersonasView`. Styles are intentionally the same
 * CSS Module classes so the drawer remains visually identical.
 */
const PersonaEditorDrawer: React.FC<PersonaEditorDrawerProps> = ({
  open,
  isNew,
  dirty,
  draft,
  saving,
  deleting,
  personaCount,
  selectedRecord,
  selectedId,
  advancedOpen,
  frontmatterHint,
  formError,
  onClose,
  onForceClose,
  onDelete,
  onPush,
  onPreview,
  onSave,
  onDraftChange,
  onAdvancedOpenChange,
  onBodyChange,
  onApplyFrontmatter,
  onIgnoreFrontmatter,
}) => {
  const { t } = useTranslation();

  const advancedConfiguredCount =
    (draft.sortOrder !== null ? 1 : 0)
    + (draft.harnessText.trim() ? 1 : 0)
    + (draft.modelText.trim() ? 1 : 0);

  return (
    <Drawer
      open={open}
      size={820}
      onClose={onClose}
      onDeactivateClose={onForceClose}
      rootClassName={styles.drawerRoot}
      styles={{
        body: {
          padding: 16,
          display: 'flex',
          flexDirection: 'column',
        },
      }}
      title={(
        <div className={styles.editorHeader}>
          <div className={styles.editorHeading}>
            <h3 className={styles.editorTitle}>
              {isNew
                ? t('plugins.personas.editor.createTitle')
                : t('plugins.personas.editor.editTitle')}
            </h3>
            <span
              className={dirty || isNew ? styles.dirtyBadge : styles.savedBadge}
            >
              {dirty || isNew
                ? t('plugins.personas.editor.dirty')
                : t('plugins.personas.editor.saved')}
            </span>
          </div>
          <span className={styles.editorCharCount}>
            {t('plugins.personas.editor.charCount', { count: draft.body.length })}
          </span>
        </div>
      )}
      footer={(
        <div className={styles.editorFooter}>
          <div className={styles.footerDanger}>
            <Tooltip
              title={personaCount <= 1
                ? t('plugins.personas.editor.deleteLastGuard')
                : undefined}
            >
              <span className={styles.deleteGuardWrap}>
                <button
                  type="button"
                  className={styles.dangerButton}
                  disabled={isNew || saving || deleting || personaCount <= 1}
                  onClick={onDelete}
                >
                  <Trash2 size={14} aria-hidden="true" />
                  <span>{t('plugins.personas.editor.delete')}</span>
                </button>
              </span>
            </Tooltip>
          </div>
          <div className={styles.footerActions}>
            <button
              type="button"
              className={styles.actionButton}
              disabled={isNew || !selectedRecord || saving}
              onClick={onPush}
            >
              <Send size={14} aria-hidden="true" />
              <span>{t('plugins.personas.editor.push')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              disabled={!draft.body.trim() || saving}
              onClick={onPreview}
            >
              <Eye size={14} aria-hidden="true" />
              <span>{t('plugins.personas.editor.preview')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              disabled={saving}
              onClick={() => onSave(false)}
            >
              <Save size={14} aria-hidden="true" />
              <span>{t('plugins.personas.editor.save')}</span>
            </button>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              disabled={saving}
              onClick={() => onSave(true)}
            >
              <Check size={14} aria-hidden="true" />
              <span>{t('plugins.personas.editor.saveAndActivate')}</span>
            </button>
          </div>
        </div>
      )}
    >
      <div className={styles.formRow}>
        <label className={styles.fieldGroup}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.editor.idLabel')}
          </span>
          <Input
            value={draft.id}
            disabled={!isNew}
            autoComplete="off"
            spellCheck={false}
            placeholder={t('plugins.personas.editor.idPlaceholder')}
            className={styles.fieldInput}
            onChange={(event) => onDraftChange((current) => ({
              ...current,
              id: event.target.value,
            }))}
          />
        </label>
        <label className={styles.fieldGroup}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.editor.nameLabel')}
          </span>
          <Input
            value={draft.name}
            autoComplete="off"
            placeholder={t('plugins.personas.editor.namePlaceholder')}
            className={styles.fieldInput}
            onChange={(event) => onDraftChange((current) => ({
              ...current,
              name: event.target.value,
            }))}
          />
        </label>
        <label className={`${styles.fieldGroup} ${styles.fieldGroupWide}`}>
          <span className={styles.fieldLabel}>
            {t('plugins.personas.editor.descriptionLabel')}
          </span>
          <Input
            value={draft.description}
            autoComplete="off"
            placeholder={t('plugins.personas.editor.descriptionPlaceholder')}
            className={styles.fieldInput}
            onChange={(event) => onDraftChange((current) => ({
              ...current,
              description: event.target.value,
            }))}
          />
        </label>
      </div>
      {!isNew ? (
        <span className={styles.fieldHint}>
          {t('plugins.personas.editor.idReadonlyHint')}
        </span>
      ) : null}

      <div className={styles.advancedSection}>
        <button
          type="button"
          className={styles.advancedToggle}
          aria-expanded={advancedOpen}
          onClick={() => onAdvancedOpenChange(!advancedOpen)}
        >
          <ChevronRight
            size={13}
            className={`${styles.chevronIcon} ${
              advancedOpen ? styles.chevronOpen : ''
            }`}
            aria-hidden="true"
          />
          <span>{t('plugins.personas.editor.advancedTitle')}</span>
          {advancedConfiguredCount > 0 ? (
            <span className={styles.advancedBadge}>{advancedConfiguredCount}</span>
          ) : null}
        </button>
        {advancedOpen ? (
          <div className={styles.advancedBody}>
            <div className={styles.formRow}>
              <label className={`${styles.fieldGroup} ${styles.fieldGroupNarrow}`}>
                <span className={styles.fieldLabel}>
                  {t('plugins.personas.editor.sortOrderLabel')}
                </span>
                <InputNumber
                  className={styles.fieldInput}
                  value={draft.sortOrder ?? undefined}
                  precision={0}
                  step={1}
                  placeholder={t('plugins.personas.editor.sortOrderPlaceholder')}
                  onChange={(value) => onDraftChange((current) => ({
                    ...current,
                    sortOrder: typeof value === 'number' ? value : null,
                  }))}
                />
              </label>
              <label className={styles.fieldGroup}>
                <span className={styles.fieldLabel}>
                  {t('plugins.personas.editor.harnessLabel')}
                </span>
                <Input
                  value={draft.harnessText}
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={t('plugins.personas.editor.harnessPlaceholder')}
                  className={styles.fieldInput}
                  onChange={(event) => onDraftChange((current) => ({
                    ...current,
                    harnessText: event.target.value,
                  }))}
                />
              </label>
              <label className={styles.fieldGroup}>
                <span className={styles.fieldLabel}>
                  {t('plugins.personas.editor.modelLabel')}
                </span>
                <Input
                  value={draft.modelText}
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={t('plugins.personas.editor.modelPlaceholder')}
                  className={styles.fieldInput}
                  onChange={(event) => onDraftChange((current) => ({
                    ...current,
                    modelText: event.target.value,
                  }))}
                />
              </label>
            </div>
            <span className={styles.fieldHint}>
              {t('plugins.personas.editor.advancedHint')}
            </span>
          </div>
        ) : null}
      </div>

      <div className={styles.bodyField}>
        <span className={styles.fieldLabel}>
          {t('plugins.personas.editor.bodyLabel')}
        </span>
        <MarkdownEditor
          key={isNew ? '__new__' : (selectedId ?? '__none__')}
          value={draft.body}
          fillHeight
          placeholder={t('plugins.personas.editor.bodyPlaceholder')}
          className={styles.bodyEditor}
          onChange={onBodyChange}
        />
        {frontmatterHint ? (
          <div className={styles.frontmatterBar}>
            <TriangleAlert size={14} aria-hidden="true" />
            <span className={styles.frontmatterText}>
              {t('plugins.personas.editor.frontmatterDetected')}
            </span>
            <button
              type="button"
              className={styles.textButton}
              onClick={onApplyFrontmatter}
            >
              {t('plugins.personas.editor.frontmatterApply')}
            </button>
            <button
              type="button"
              className={styles.textButton}
              onClick={onIgnoreFrontmatter}
            >
              {t('plugins.personas.editor.frontmatterIgnore')}
            </button>
          </div>
        ) : null}
      </div>

      {formError ? <div className={styles.formError}>{formError}</div> : null}
    </Drawer>
  );
};

export default PersonaEditorDrawer;
