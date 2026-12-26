import React from 'react';
import { Popover } from '@/ui';
import { Check, SlidersHorizontal } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import styles from './ChannelFacetedFilter.module.less';

export interface TableColumnSettingItem<K extends string = string> {
  key: K;
  label: string;
  visible: boolean;
}

interface ChannelColumnSettingsProps<K extends string = string> {
  columns: readonly TableColumnSettingItem<K>[];
  onToggle: (key: K) => void;
  onReset: () => void;
  buttonLabel?: string;
  panelTitle?: string;
  resetLabel?: string;
}

const COLUMN_POPOVER_WIDTH = 180;

function ChannelColumnSettings<K extends string = string>({
  columns,
  onToggle,
  onReset,
  buttonLabel,
  panelTitle,
  resetLabel,
}: ChannelColumnSettingsProps<K>) {
  const { t } = useTranslation();
  const [open, setOpen] = React.useState(false);

  const triggerLabel = buttonLabel ?? t('plugins.accounts.columns.settings');
  const title = panelTitle ?? t('plugins.accounts.columns.toggleTitle');
  const resetText = resetLabel ?? t('plugins.accounts.columns.reset');
  const hasHiddenColumns = columns.some((column) => !column.visible);

  const content = (
    <div
      className={styles.popoverContent}
      style={{ width: COLUMN_POPOVER_WIDTH }}
      role="dialog"
      aria-label={title}
    >
      <div className={styles.panelHeader}>{title}</div>
      <div className={styles.footerDivider} />
      <div className={styles.optionList}>
        {columns.map((column) => {
          const isVisible = column.visible;
          return (
            <button
              key={column.key}
              type="button"
              className={styles.optionButton}
              aria-pressed={isVisible}
              onClick={() => onToggle(column.key)}
            >
              <span
                className={`${styles.checkbox}${isVisible ? ` ${styles.checkboxChecked}` : ''}`}
                aria-hidden="true"
              >
                {isVisible ? <Check size={11} /> : null}
              </span>
              <span className={styles.optionLabel}>{column.label}</span>
            </button>
          );
        })}
      </div>
      {hasHiddenColumns ? (
        <>
          <div className={styles.footerDivider} />
          <button
            type="button"
            className={styles.footerButton}
            onClick={onReset}
          >
            {resetText}
          </button>
        </>
      ) : null}
    </div>
  );

  return (
    <Popover
      trigger="click"
      placement="bottomRight"
      arrow={false}
      open={open}
      onOpenChange={setOpen}
      rootClassName={styles.popoverRoot}
      content={content}
    >
      <button
        type="button"
        className={`${styles.trigger} ${styles.triggerSolid}`}
        aria-haspopup="dialog"
        aria-expanded={open}
      >
        <SlidersHorizontal
          size={13}
          className={styles.triggerIcon}
          aria-hidden="true"
        />
        <span>{triggerLabel}</span>
      </button>
    </Popover>
  );
}

export default ChannelColumnSettings;
