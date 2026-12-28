import React from 'react';
import { Button, Modal } from '@/ui';
import { useTranslation } from 'react-i18next';

import MarkdownEditor from '@/components/common/MarkdownEditor';
import {
  PROMPT_EDITOR_MODAL_HEIGHT,
  STANDARD_FORM_MODAL_WIDTH,
} from '@/components/common/modalLayout';

import styles from './OpenCodeAgentPromptModal.module.less';

interface OpenCodeAgentPromptModalProps {
  open: boolean;
  agentName: string;
  initialValue?: string;
  hint?: string;
  onCancel: () => void;
  onSave: (prompt: string | undefined) => Promise<void> | void;
}

const OpenCodeAgentPromptModal: React.FC<OpenCodeAgentPromptModalProps> = ({
  open,
  agentName,
  initialValue,
  hint,
  onCancel,
  onSave,
}) => {
  const { t } = useTranslation();
  const [draft, setDraft] = React.useState('');
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    if (open) {
      setDraft(initialValue ?? '');
    }
  }, [initialValue, open]);

  const handleSave = async () => {
    setSaving(true);
    try {
      await onSave(draft.trim() ? draft : undefined);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      title={t('opencode.agentSettings.promptEditorTitle', { name: agentName })}
      open={open}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      onCancel={onCancel}
      // Also opened from inside the add-agent modal (default z-index 1000);
      // as a sibling modal it cannot inherit ZIndexContext, and antd portals
      // keep their container in body after first open, so it needs an explicit
      // higher z-index.
      zIndex={1100}
      footer={[
        <Button key="cancel" onClick={onCancel}>
          {t('common.cancel')}
        </Button>,
        <Button key="save" type="primary" loading={saving} onClick={() => void handleSave()}>
          {t('opencode.agentSettings.savePrompt')}
        </Button>,
      ]}
    >
      <div className={styles.content}>
        <div className={styles.hint}>
          {hint ?? t('opencode.agentSettings.promptEditorHint', { name: agentName })}
        </div>
        <MarkdownEditor
          value={draft}
          onChange={(value) => setDraft(value)}
          height={PROMPT_EDITOR_MODAL_HEIGHT}
          resizable={false}
          placeholder={t('opencode.agentSettings.promptPlaceholder')}
        />
      </div>
    </Modal>
  );
};

export default OpenCodeAgentPromptModal;
