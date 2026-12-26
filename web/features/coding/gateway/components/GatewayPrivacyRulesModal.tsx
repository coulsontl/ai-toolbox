import React from 'react';
import { App, Modal } from 'antd';
import { useTranslation } from 'react-i18next';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  previewGatewayPrivacySettings,
  updateGatewayPrivacySettings,
  type GatewayPrivacyPreview,
  type GatewayPrivacySettings,
} from '@/services/gatewayPrivacyApi';
import {
  privacyPolicyDraftFromSettings,
  type GatewayPrivacyPolicyDraft,
} from '../utils/gatewayPrivacyDraft';
import {
  withPrivacyModelScore,
  withPrivacyModelSelected,
} from '../utils/gatewayPrivacyModel';
import GatewayPrivacyActionsSection from './GatewayPrivacyActionsSection';
import GatewayPrivacyAllowlistSection from './GatewayPrivacyAllowlistSection';
import GatewayPrivacyBuiltinSection from './GatewayPrivacyBuiltinSection';
import GatewayPrivacyCustomRulesSection from './GatewayPrivacyCustomRulesSection';
import GatewayPrivacyModelSection from './GatewayPrivacyModelSection';
import GatewayPrivacyPreviewSection from './GatewayPrivacyPreviewSection';
import GatewayPrivacyRouteToSection from './GatewayPrivacyRouteToSection';
import GatewayPrivacyRulePacksSection from './GatewayPrivacyRulePacksSection';
import GatewayPrivacyWordsSection from './GatewayPrivacyWordsSection';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  settings: GatewayPrivacySettings;
  onClose: () => void;
  onSaved: (settings: GatewayPrivacySettings) => void;
}

const GatewayPrivacyRulesModal: React.FC<Props> = ({ settings, onClose, onSaved }) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const [draft, setDraft] = React.useState<GatewayPrivacyPolicyDraft>(
    () => privacyPolicyDraftFromSettings(settings),
  );
  const [allowlistText, setAllowlistText] = React.useState(() => settings.rules.allowlist.join('\n'));
  const [text, setText] = React.useState('');
  const [preview, setPreview] = React.useState<GatewayPrivacyPreview | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [testing, setTesting] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [activeTab, setActiveTab] = React.useState('builtins');
  const [visitedTabs, setVisitedTabs] = React.useState<Set<string>>(
    () => new Set(['builtins']),
  );
  const revision = React.useRef(0);
  const busy = React.useRef(false);
  React.useEffect(() => () => { revision.current += 1; }, []);

  const change = (next: GatewayPrivacyPolicyDraft) => {
    revision.current += 1;
    setDraft(next);
    setPreview(null);
    setTesting(false);
    setError(null);
  };

  const copyText = React.useCallback(async (value: string) => {
    try {
      await copyTextToClipboard(value);
      message.success(t('gateway.privacy.transfer.copied'));
    } catch (copyError) {
      message.error(t('gateway.privacy.transfer.copyFailed', { error: String(copyError) }));
    }
  }, [message, t]);

  const save = async () => {
    if (busy.current) return;
    busy.current = true;
    revision.current += 1;
    setSaving(true);
    setTesting(false);
    setError(null);
    try {
      onSaved(await updateGatewayPrivacySettings({
        ...draft,
        route_to: draft.route_to?.trim() || null,
      }));
    } catch (saveError) {
      setError(String(saveError));
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };

  const test = async () => {
    const request = ++revision.current;
    setTesting(true);
    setPreview(null);
    setError(null);
    try {
      const snapshot: GatewayPrivacySettings = { ...settings, ...draft };
      const result = await previewGatewayPrivacySettings(snapshot, text);
      if (request === revision.current) setPreview(result);
    } catch (testError) {
      if (request === revision.current) setError(String(testError));
    } finally {
      if (request === revision.current) setTesting(false);
    }
  };

  const handleTestTextChange = (value: string) => {
    revision.current += 1;
    setText(value);
    setPreview(null);
    setTesting(false);
    setError(null);
  };

  const handleAllowlistTextChange = (value: string) => {
    setAllowlistText(value);
    change({
      ...draft,
      rules: {
        ...draft.rules,
        allowlist: value.split(/\r?\n/).filter((item) => item.length > 0),
      },
    });
  };

  const handleAllowlistReplace = (values: string[]) => {
    setAllowlistText(values.join('\n'));
    change({ ...draft, rules: { ...draft.rules, allowlist: values } });
  };

  const handleTabChange = (nextTab: string) => {
    setActiveTab(nextTab);
    setVisitedTabs((current) => (
      current.has(nextTab) ? current : new Set(current).add(nextTab)
    ));
  };

  const tabItems = [
    {
      key: 'builtins',
      label: t('gateway.privacy.tabs.builtins'),
      content: (
        <GatewayPrivacyBuiltinSection
          builtins={draft.rules.builtins}
          keepKeyShape={draft.keep_key_shape}
          disabled={saving}
          onChange={(builtins) => change({
            ...draft,
            rules: { ...draft.rules, builtins },
          })}
          onKeepKeyShapeChange={(keep_key_shape) => change({ ...draft, keep_key_shape })}
        />
      ),
    },
    {
      key: 'model',
      label: t('gateway.privacy.tabs.model'),
      content: (
        <GatewayPrivacyModelSection
          model={draft.model}
          modelScores={draft.model_scores}
          disabled={saving}
          onToggle={(enabled) => change({ ...draft, model: { ...draft.model, enabled } })}
          onSelect={(modelId) => change(withPrivacyModelSelected(draft, modelId))}
          onScoreChange={(modelId, score) => change(
            withPrivacyModelScore(draft, modelId, score),
          )}
        />
      ),
    },
    {
      key: 'rulePacks',
      label: t('gateway.privacy.tabs.rulePacks'),
      content: (
        <GatewayPrivacyRulePacksSection
          switches={draft.plugin_rule_categories ?? {}}
          disabled={saving}
          onChange={(plugin_rule_categories) => change({ ...draft, plugin_rule_categories })}
        />
      ),
    },
    {
      key: 'actions',
      label: t('gateway.privacy.tabs.actions'),
      content: (
        <div className={styles.list}>
          <GatewayPrivacyActionsSection
            draft={draft}
            disabled={saving}
            onChangeActions={(actions) => change({ ...draft, actions })}
            onChangeNotify={(notify_masked) => change({ ...draft, notify_masked })}
          />
          <GatewayPrivacyRouteToSection
            routeTo={draft.route_to}
            disabled={saving}
            onChange={(route_to) => change({ ...draft, route_to })}
          />
        </div>
      ),
    },
    {
      key: 'words',
      label: t('gateway.privacy.tabs.words'),
      content: (
        <GatewayPrivacyWordsSection
          words={draft.words}
          anyCase={draft.words_any_case}
          whole={draft.words_whole}
          disabled={saving}
          onCopyText={copyText}
          onChange={(patch) => change({ ...draft, ...patch })}
        />
      ),
    },
    {
      key: 'custom',
      label: t('gateway.privacy.tabs.custom'),
      content: (
        <GatewayPrivacyCustomRulesSection
          rules={draft.rules.custom}
          disabled={saving}
          onCopyText={copyText}
          onChange={(custom) => change({
            ...draft,
            rules: { ...draft.rules, custom },
          })}
        />
      ),
    },
    {
      key: 'allowlist',
      label: t('gateway.privacy.tabs.allowlist'),
      content: (
        <GatewayPrivacyAllowlistSection
          text={allowlistText}
          values={draft.rules.allowlist}
          disabled={saving}
          onCopyText={copyText}
          onTextChange={handleAllowlistTextChange}
          onReplaceValues={handleAllowlistReplace}
        />
      ),
    },
    {
      key: 'test',
      label: t('gateway.privacy.tabs.test'),
      content: (
        <GatewayPrivacyPreviewSection
          text={text}
          preview={preview}
          testing={testing}
          disabled={saving}
          onTextChange={handleTestTextChange}
          onRun={() => { void test(); }}
        />
      ),
    },
  ];

  return (
    <Modal
      open
      title={t('gateway.privacy.manage')}
      width="min(980px, 100%)"
      destroyOnHidden
      onCancel={onClose}
      onOk={() => { void save(); }}
      confirmLoading={saving}
      okText={t('gateway.privacy.save')}
      cancelText={t('gateway.privacy.cancel')}
      closable={!saving}
      maskClosable={!saving}
      keyboard={!saving}
      cancelButtonProps={{ disabled: saving }}
    >
      <p className={styles.helper}>{t('gateway.privacy.scopeHint')}</p>
      <SegmentedTabs<string>
        role="tablist"
        ariaLabel={t('gateway.privacy.manage')}
        value={activeTab}
        options={tabItems.map((item) => ({ value: item.key, label: item.label }))}
        onChange={handleTabChange}
        style={{ marginTop: 12 }}
      />
      <div style={{ marginTop: 12 }}>
        {tabItems.map((item) => (
          visitedTabs.has(item.key) ? (
            <div key={item.key} hidden={activeTab !== item.key}>
              {item.content}
            </div>
          ) : null
        ))}
      </div>
      {error && (
        <p className={styles.error} role="alert">
          {t('gateway.privacy.validationFailed', { error })}
        </p>
      )}
      <p className={`${styles.helper} ${styles.footerHint}`}>{t('gateway.privacy.historyHint')}</p>
    </Modal>
  );
};

export default GatewayPrivacyRulesModal;
