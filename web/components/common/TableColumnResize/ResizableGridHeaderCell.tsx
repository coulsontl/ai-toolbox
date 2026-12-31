import React from 'react';

import ColumnResizeHandle from './ColumnResizeHandle';
import styles from './ResizableGridHeaderCell.module.less';

export interface ResizableGridHeaderCellProps {
  children: React.ReactNode;
  onResizeStart: (event: React.PointerEvent<HTMLSpanElement>) => void;
  onReset: () => void;
  active?: boolean;
  placement?: 'between' | 'edge';
  align?: 'left' | 'right';
  gap?: number;
  title?: string;
  className?: string;
}

export function ResizableGridHeaderCell({
  children,
  onResizeStart,
  onReset,
  active = false,
  placement = 'between',
  align = 'left',
  gap,
  title,
  className,
}: ResizableGridHeaderCellProps) {
  const cellClassName = [
    styles.gridHeaderCell,
    placement === 'edge' ? styles.gridHeaderCellEdge : styles.gridHeaderCellBetween,
    align === 'right' ? styles.gridHeaderCellRight : null,
    className,
  ]
    .filter(Boolean)
    .join(' ');
  const cellStyle = gap !== undefined
    ? ({ '--col-resize-gap': `${gap}px` } as React.CSSProperties)
    : undefined;

  return (
    <span
      className={cellClassName}
      style={cellStyle}
      data-resizable-col="true"
    >
      <span className={styles.gridHeaderLabel}>{children}</span>
      <ColumnResizeHandle
        placement={placement}
        active={active}
        title={title}
        onResizeStart={onResizeStart}
        onReset={onReset}
      />
    </span>
  );
}

export default ResizableGridHeaderCell;
