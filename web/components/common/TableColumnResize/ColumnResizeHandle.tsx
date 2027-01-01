import React from 'react';
import { useTranslation } from 'react-i18next';

import styles from './ColumnResizeHandle.module.less';

export interface ColumnResizeHandleProps {
  onResizeStart: (event: React.PointerEvent<HTMLSpanElement>) => void;
  onReset: () => void;
  active?: boolean;
  title?: string;
  placement?: 'between' | 'edge';
  className?: string;
}

export function ColumnResizeHandle({
  onResizeStart,
  onReset,
  active = false,
  title,
  placement = 'edge',
  className,
}: ColumnResizeHandleProps) {
  const { t } = useTranslation();
  const hint = title ?? t('common.table.resizeColumnHint');
  const handleClassName = [
    styles.handle,
    placement === 'between' ? styles.between : styles.edge,
    active ? styles.active : null,
    className,
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <span
      role="separator"
      aria-orientation="vertical"
      aria-label={hint}
      title={hint}
      data-resizing={active ? 'true' : undefined}
      className={handleClassName}
      onPointerDown={onResizeStart}
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => {
        event.preventDefault();
        event.stopPropagation();
        onReset();
      }}
    />
  );
}

export default ColumnResizeHandle;
