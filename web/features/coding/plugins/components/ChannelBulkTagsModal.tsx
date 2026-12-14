import React from 'react';
import { Modal } from 'antd';
import { Tag as TagIcon } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  bulkManageChannelTags,
  type BulkManageChannelTagsResult,
} from '@/services';
import {
  computeCommonChannelTags,
  diffBulkChannelTags,
  type ChannelListRow,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import ChannelTagsInput from './ChannelTagsInput';
import styles from './CustomChannelModals.module.less';

interface ChannelBulkTagsModalProps {
  open: boolean;
  selectedRows: ChannelListRow[];
  allTags?: string[];
  onClose: () => void;
  onApplied: (result: BulkManageChannelTagsResult) => void;
}

/**
 * Edit the tags shared by the selected channels in one call.
 *
 * The draft starts from the selected channels' common tags: tags added here are
 * applied to every selected channel, and removing a common tag removes it from
 * every selected channel.
 */
const ChannelBulkTagsModal: React.FC<ChannelBulkTagsModalProps> = ({
  open,
  selectedRows,
  allTags = [],
  onClose,
  onApplied,
}) => {
  const { t } = useTranslation();

  const [draftTags, setDraftTags] = React.useState<string[]>([]);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const lastInitRef = React.useRef<string | null>(null);

  const selectedIds = React.useMemo(
    () => selectedRows.map((row) => row.provider.id),
    [selectedRows],
  );
  const selectedKey = selectedIds.join('\u0000');
  const commonTags = React.useMemo(
    () => computeCommonChannelTags(selectedRows, selectedIds),
    [selectedIds, selectedRows],
  );

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      setSaving(false);
      setFormError(null);
      return;
    }
    if (lastInitRef.current === selectedKey) {
      return;
    }
    lastInitRef.current = selectedKey;
    setDraftTags(commonTags);
    setSaving(false);
    setFormError(null);
  }, [commonTags, open, selectedKey]);

  const diff = React.useMemo(
    () => diffBulkChannelTags(commonTags, draftTags),
    [commonTags, draftTags],
  );
  const hasChanges = diff.addTags.length > 0 || diff.removeTags.length > 0;

  const handleApply = async () => {
    if (!hasChanges || saving || selectedIds.length === 0) {
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const result = await bulkManageChannelTags({
        channelIds: selectedIds,
        addTags: diff.addTags,
        removeTags: diff.removeTags,
      });
      onApplied(result);
    } catch (error) {
      setFormError(
        t('plugins.accounts.tags.bulk.applyFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={t('plugins.accounts.tags.bulk.title')}
      width="min(520px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <span className={styles.sectionHint}>
          {t('plugins.accounts.tags.bulk.selectedHint', { count: selectedIds.length })}
        </span>
        <div className={`${styles.formFieldRow} ${styles.apiKeyFieldRow}`}>
          <span className={styles.formLabel}>
            {t('plugins.accounts.tags.label')}
          </span>
          <div className={styles.formControlStack}>
            <ChannelTagsInput
              className={styles.tagsSelect}
              value={draftTags}
              onChange={setDraftTags}
              suggestions={allTags}
              placeholder={t('plugins.accounts.tags.placeholder')}
              ariaLabel={t('plugins.accounts.tags.label')}
              disabled={saving}
            />
            <span className={styles.sectionHint}>
              {commonTags.length === 0
                ? t('plugins.accounts.tags.bulk.noCommonHint')
                : t('plugins.accounts.tags.bulk.commonHint')}
            </span>
          </div>
        </div>

        {formError ? <InlineNotice type="error" title={formError} /> : null}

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
            disabled={!hasChanges || saving || selectedIds.length === 0}
            onClick={() => void handleApply()}
          >
            <TagIcon size={14} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.accounts.tags.bulk.applying')
                : t('plugins.accounts.tags.bulk.apply')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ChannelBulkTagsModal;
