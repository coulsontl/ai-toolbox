import React from 'react';
import { Modal, Button, Typography, message } from '@/ui';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import {
  COMMON_CONFIG_EDITOR_HEIGHT,
  STANDARD_FORM_MODAL_WIDTH,
} from '@/components/common/modalLayout';
import {
  parseImportedConfigText,
  type ImportedConfigData,
} from './importJsonConfigUtils';

const { Text } = Typography;

interface ImportJsonConfigModalProps {
  open: boolean;
  onCancel: () => void;
  onImport: (data: ImportedConfigData, mode: 'core' | 'full') => void;
  /** 'omo' for Oh My OpenAgent, 'omos' for Oh My OpenCode Slim */
  variant: 'omo' | 'omos';
}

const ImportJsonConfigModal: React.FC<ImportJsonConfigModalProps> = ({
  open,
  onCancel,
  onImport,
  variant,
}) => {
  const { t } = useTranslation();
  const jsonRawRef = React.useRef<string>('');
  const [parsed, setParsed] = React.useState<{
    agents?: Record<string, Record<string, unknown>>;
    categories?: Record<string, Record<string, unknown>>;
    otherFields?: Record<string, unknown>;
  } | null>(null);

  // Reset state when modal opens/closes
  React.useEffect(() => {
    if (!open) {
      jsonRawRef.current = '';
      setParsed(null);
    }
  }, [open]);

  const handleParse = () => {
    const raw = jsonRawRef.current.trim();
    if (!raw) {
      message.warning(t('opencode.ohMyOpenCode.importFromJsonEmpty'));
      return;
    }

    try {
      const nextParsed = parseImportedConfigText(raw, variant);
      if (!nextParsed) {
        message.warning(t('opencode.ohMyOpenCode.importFromJsonEmpty'));
        return;
      }

      setParsed(nextParsed);
    } catch {
      message.error(t('opencode.ohMyOpenCode.importFromJsonInvalidFormat'));
    }
  };

  const handleImport = (mode: 'core' | 'full') => {
    if (!parsed) return;
    onImport(
      {
        agents: parsed.agents,
        categories: parsed.categories,
        otherFields: mode === 'full' ? parsed.otherFields : undefined,
      },
      mode,
    );
  };

  const agentCount = parsed?.agents ? Object.keys(parsed.agents).length : 0;
  const categoryCount = parsed?.categories ? Object.keys(parsed.categories).length : 0;
  const otherFieldCount = parsed?.otherFields ? Object.keys(parsed.otherFields).length : 0;
  const jsonPlaceholder = variant === 'omo'
    ? `{
  "agents": {
    "Coder": { "model": "..." },
    "Architect": { "model": "..." }
  },
  "categories": {
    "coding": { "model": "..." }
  }
}`
    : `{
  "preset": "openai",
  "presets": {
    "openai": {
      "orchestrator": { "model": "..." },
      "oracle": { "model": "..." }
    }
  }
}`;

  return (
    <Modal
      title={t('opencode.ohMyOpenCode.importFromJsonTitle')}
      open={open}
      onCancel={onCancel}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      footer={
        parsed ? (
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <Button onClick={onCancel}>
              {t('common.cancel')}
            </Button>
            <Button
              type="default"
              onClick={() => handleImport('core')}
            >
              {variant === 'omo'
                ? t('opencode.ohMyOpenCode.importFromJsonModeCore')
                : t('opencode.ohMyOpenCode.importFromJsonModeCoreSlim')}
            </Button>
            <Button
              type="primary"
              onClick={() => handleImport('full')}
            >
              {t('opencode.ohMyOpenCode.importFromJsonModeFull')}
            </Button>
          </div>
        ) : (
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <Button onClick={onCancel}>
              {t('common.cancel')}
            </Button>
            <Button type="primary" onClick={handleParse}>
              {t('opencode.ohMyOpenCode.importFromJsonParse')}
            </Button>
          </div>
        )
      }
    >
      <Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 12 }}>
        {variant === 'omo'
          ? t('opencode.ohMyOpenCode.importFromJsonHint')
          : t('opencode.ohMyOpenCode.importFromJsonHintSlim')}
      </Text>

      <JsonEditor
        onChange={(value) => {
          if (value === null || value === undefined) {
            jsonRawRef.current = '';
          } else if (typeof value === 'string') {
            jsonRawRef.current = value;
          } else {
            jsonRawRef.current = JSON.stringify(value, null, 2);
          }
          // Reset parsed state when content changes
          if (parsed) setParsed(null);
        }}
        height={COMMON_CONFIG_EDITOR_HEIGHT}
        resizable={false}
        mode="text"
        placeholder={jsonPlaceholder}
      />

      {parsed && (
        <div style={{ marginTop: 12, padding: '8px 12px', background: 'var(--color-bg-hover)', borderRadius: 8, fontSize: 12 }}>
          <Text type="secondary">
            {t('opencode.ohMyOpenCode.importFromJsonParsed', {
              agentCount,
              categoryCount,
              otherFieldCount,
            })}
          </Text>
        </div>
      )}
    </Modal>
  );
};

export default ImportJsonConfigModal;
