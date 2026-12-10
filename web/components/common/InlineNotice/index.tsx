import React from 'react';
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Info,
  X,
} from 'lucide-react';
import styles from './InlineNotice.module.less';

export type InlineNoticeType = 'info' | 'warning' | 'error' | 'success';

export interface InlineNoticeProps {
  type?: InlineNoticeType;
  /** Primary notice copy. */
  title?: React.ReactNode;
  /** Optional secondary detail (e.g. file path, error details, bullet list). */
  description?: React.ReactNode;
  /** Optional trailing action button or controls. */
  action?: React.ReactNode;
  /** Render a compact close button. */
  closable?: boolean;
  onClose?: () => void;
  className?: string;
  style?: React.CSSProperties;
}

const ICON_BY_TYPE: Record<InlineNoticeType, React.FC<{ size?: number; strokeWidth?: number }>> = {
  info: Info,
  warning: AlertTriangle,
  error: AlertCircle,
  success: CheckCircle2,
};

const CLASS_BY_TYPE: Record<InlineNoticeType, string> = {
  info: styles.info,
  warning: styles.warning,
  error: styles.error,
  success: styles.success,
};

/**
 * Compact self-drawn notice bar for modals and modal-embedded sections.
 *
 * Replaces Ant Design `<Alert>` inside modals: antd's with-description layout
 * switches to a 24px icon and oversized padding that steals vertical space from
 * editors and forms. All colours come from theme CSS variables so light and
 * dark modes stay balanced.
 */
const InlineNotice: React.FC<InlineNoticeProps> = ({
  type = 'info',
  title,
  description,
  action,
  closable = false,
  onClose,
  className,
  style,
}) => {
  const Icon = ICON_BY_TYPE[type];
  const hasTitle = title !== undefined && title !== null && title !== '';
  const hasDescription = description !== undefined && description !== null && description !== '';
  const role = type === 'error' || type === 'warning' ? 'alert' : 'status';

  return (
    <div
      role={role}
      className={[styles.notice, CLASS_BY_TYPE[type], className].filter(Boolean).join(' ')}
      style={style}
    >
      <span className={styles.icon} aria-hidden="true">
        <Icon size={14} strokeWidth={2} />
      </span>
      <div className={styles.body}>
        {hasTitle ? (
          <div className={hasDescription ? `${styles.title} ${styles.titleWithDescription}` : styles.title}>
            {title}
          </div>
        ) : null}
        {hasDescription ? (
          <div className={hasTitle ? styles.description : styles.title}>{description}</div>
        ) : null}
      </div>
      {action ? <div className={styles.action}>{action}</div> : null}
      {closable ? (
        <button
          type="button"
          className={styles.closeButton}
          onClick={onClose}
          aria-label="Close"
        >
          <X size={13} strokeWidth={2} />
        </button>
      ) : null}
    </div>
  );
};

export default InlineNotice;
