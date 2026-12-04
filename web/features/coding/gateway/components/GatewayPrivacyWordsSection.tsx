import React from 'react';
import { Button, Input, Switch, Tag } from 'antd';
import { Plus } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  mergePrivacyWords,
  parsePrivacyWordImport,
} from '../utils/gatewayPrivacyDraft';
import GatewayPrivacyImportPanel from './GatewayPrivacyImportPanel';
import GatewayPrivacyTransferButtons from './GatewayPrivacyTransferButtons';
import styles from './GatewayPrivacySettings.module.less';

const MAX_WORDS = 500;

interface Props {
  words: string[];
  anyCase: boolean;
  whole: boolean;
  disabled: boolean;
  onCopyText: (text: string) => Promise<void>;
  onChange: (patch: {
    words?: string[];
    words_any_case?: boolean;
    words_whole?: boolean;
  }) => void;
}

const GatewayPrivacyWordsSection: React.FC<Props> = ({
  words,
  anyCase,
  whole,
  disabled,
  onCopyText,
  onChange,
}) => {
  const { t } = useTranslation();
  const [newWord, setNewWord] = React.useState('');
  const [importOpen, setImportOpen] = React.useState(false);

  const addWord = () => {
    const word = newWord.trim();
    if (word.length === 0 || words.includes(word) || words.length >= MAX_WORDS) return;
    onChange({ words: [...words, word] });
    setNewWord('');
  };

  const applyImport = (raw: string) => {
    onChange({ words: mergePrivacyWords(words, parsePrivacyWordImport(raw)) });
    setImportOpen(false);
  };

  return (
    <div className={styles.list}>
      <p className={styles.helper}>{t('gateway.privacy.words.hint')}</p>
      <GatewayPrivacyTransferButtons
        disabled={disabled}
        copyDisabled={words.length === 0}
        importOpen={importOpen}
        onCopy={() => { void onCopyText(words.join('\n')); }}
        onToggleImport={() => setImportOpen((open) => !open)}
      />
      {importOpen && (
        <GatewayPrivacyImportPanel
          hint={t('gateway.privacy.words.importHint')}
          placeholder={t('gateway.privacy.words.importPlaceholder')}
          applyLabel={t('gateway.privacy.transfer.apply')}
          error={null}
          disabled={disabled}
          onApply={applyImport}
          onCancel={() => setImportOpen(false)}
        />
      )}
      <div className={styles.wordInputRow}>
        <Input
          aria-label={t('gateway.privacy.words.placeholder')}
          placeholder={t('gateway.privacy.words.placeholder')}
          value={newWord}
          disabled={disabled}
          maxLength={200}
          onChange={(event) => setNewWord(event.target.value)}
          onPressEnter={addWord}
        />
        <Button
          className={styles.actionButton}
          disabled={disabled || newWord.trim().length === 0 || words.length >= MAX_WORDS}
          icon={<Plus size={14} aria-hidden="true" />}
          onClick={addWord}
        >
          {t('gateway.privacy.words.add')}
        </Button>
      </div>
      {words.length === 0
        ? <p className={styles.empty}>{t('gateway.privacy.words.empty')}</p>
        : (
          <div className={styles.wordList}>
            {words.map((word) => (
              <Tag
                key={word}
                className={styles.wordTag}
                closable={!disabled}
                onClose={() => onChange({ words: words.filter((item) => item !== word) })}
              >
                {word}
              </Tag>
            ))}
          </div>
        )}
      <div className={styles.optionRow}>
        <div className={styles.grow}>
          <span id="privacy-words-any-case">{t('gateway.privacy.words.anyCase')}</span>
        </div>
        <Switch
          size="small"
          aria-labelledby="privacy-words-any-case"
          disabled={disabled}
          checked={anyCase}
          onChange={(checked) => onChange({ words_any_case: checked })}
        />
      </div>
      <div className={styles.optionRow}>
        <div className={styles.grow}>
          <span id="privacy-words-whole">{t('gateway.privacy.words.whole')}</span>
        </div>
        <Switch
          size="small"
          aria-labelledby="privacy-words-whole"
          disabled={disabled}
          checked={whole}
          onChange={(checked) => onChange({ words_whole: checked })}
        />
      </div>
    </div>
  );
};

export default GatewayPrivacyWordsSection;
