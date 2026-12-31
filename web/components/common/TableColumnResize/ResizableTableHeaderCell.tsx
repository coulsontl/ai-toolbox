import React from 'react';

import ColumnResizeHandle from './ColumnResizeHandle';
import styles from './ColumnResizeHandle.module.less';

export interface ResizableTableHeaderCellProps
  extends React.ThHTMLAttributes<HTMLTableCellElement> {
  resizable?: boolean;
  resizing?: boolean;
  resizeTitle?: string;
  onResizeStart?: (event: React.PointerEvent<HTMLSpanElement>) => void;
  onResizeReset?: () => void;
}

export function ResizableTableHeaderCell({
  resizable = false,
  resizing = false,
  resizeTitle,
  onResizeStart,
  onResizeReset,
  children,
  className,
  ...rest
}: ResizableTableHeaderCellProps) {
  const isResizable = Boolean(resizable && onResizeStart && onResizeReset);
  const cellClassName = [className, isResizable ? styles.resizableTh : null]
    .filter(Boolean)
    .join(' ');

  return (
    <th
      {...rest}
      className={cellClassName || undefined}
      data-resizable-col={isResizable ? 'true' : undefined}
    >
      {children}
      {resizable && onResizeStart && onResizeReset ? (
        <ColumnResizeHandle
          placement="edge"
          active={resizing}
          title={resizeTitle}
          onResizeStart={onResizeStart}
          onReset={onResizeReset}
        />
      ) : null}
    </th>
  );
}

export default ResizableTableHeaderCell;
