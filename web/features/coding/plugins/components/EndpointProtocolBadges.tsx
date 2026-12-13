import React from 'react';
import { Tooltip } from 'antd';
import { Google } from '@lobehub/icons';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import type {
  CustomChannelEndpointOverride,
  CustomChannelProtocol,
} from '@/services';
import styles from './EndpointProtocolBadges.module.less';

const PROTOCOL_BADGE_CLASS: Record<CustomChannelProtocol, string> = {
  'openai-chat': styles.badgeChat,
  'openai-responses': styles.badgeResponses,
  anthropic: styles.badgeAnthropic,
  gemini: styles.badgeGemini,
};

/** Localized protocol name shared by the table tooltips and the endpoint dialog. */
export function endpointProtocolLabel(
  t: TFunction,
  protocol: CustomChannelProtocol,
): string {
  switch (protocol) {
    case 'openai-chat':
      return t('plugins.accounts.custom.protocol.openaiChat');
    case 'openai-responses':
      return t('plugins.accounts.custom.protocol.openaiResponses');
    case 'anthropic':
      return t('plugins.accounts.custom.protocol.anthropic');
    case 'gemini':
      return t('plugins.accounts.custom.protocol.gemini');
    default:
      return protocol;
  }
}

/** Chat completions: a minimal conversation bubble. */
const ChatProtocolIcon: React.FC = () => (
  <svg
    width={14}
    height={14}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.9}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M21 11.5a8.38 8.38 0 0 1-.9 3.8 8.5 8.5 0 0 1-7.6 4.7 8.38 8.38 0 0 1-3.8-.9L3 21l1.9-5.7a8.38 8.38 0 0 1-.9-3.8 8.5 8.5 0 0 1 4.7-7.6 8.38 8.38 0 0 1 3.8-.9h.5a8.48 8.48 0 0 1 8 8z" />
    <path d="M8.5 10.5h7M8.5 14h4.5" />
  </svg>
);

/** Responses: a generated response burst, distinct from plain chat. */
const ResponsesProtocolIcon: React.FC = () => (
  <svg
    width={14}
    height={14}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.9}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M12 3.5c.35 3.1 2.4 5.15 5.5 5.5-3.1.35-5.15 2.4-5.5 5.5-.35-3.1-2.4-5.15-5.5-5.5 3.1-.35 5.15-2.4 5.5-5.5z" />
    <path d="M18 14.5c.17 1.55 1.2 2.58 2.75 2.75-1.55.17-2.58 1.2-2.75 2.75-.17-1.55-1.2-2.58-2.75-2.75 1.55-.17 2.58-1.2 2.75-2.75z" />
  </svg>
);

/** Anthropic messages: the slanted mark of the Messages API. */
const MessagesProtocolIcon: React.FC = () => (
  <svg
    width={14}
    height={14}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth={1.9}
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
  >
    <path d="M6.5 19.5 12 4.5l5.5 15" />
    <path d="M8.4 14.5h7.2" />
  </svg>
);

function ProtocolMark({ protocol }: { protocol: CustomChannelProtocol }) {
  switch (protocol) {
    case 'openai-chat':
      return <ChatProtocolIcon />;
    case 'openai-responses':
      return <ResponsesProtocolIcon />;
    case 'anthropic':
      return <MessagesProtocolIcon />;
    case 'gemini':
      return <Google size={14} />;
    default:
      return null;
  }
}

/** One fixed-size circular protocol badge, reused by the table and the dialog. */
export const EndpointProtocolBadge: React.FC<{
  protocol: CustomChannelProtocol;
}> = ({ protocol }) => {
  const { t } = useTranslation();
  const label = endpointProtocolLabel(t, protocol);
  return (
    <span
      className={`${styles.badge} ${PROTOCOL_BADGE_CLASS[protocol]}`}
      role="img"
      aria-label={label}
    >
      <ProtocolMark protocol={protocol} />
    </span>
  );
};

interface ProtocolTooltipContentProps {
  protocol: CustomChannelProtocol;
  /** Undefined for plugin channels, where the primary endpoint concept does not apply. */
  isPrimary?: boolean;
  override?: CustomChannelEndpointOverride;
}

const ProtocolTooltipContent: React.FC<ProtocolTooltipContentProps> = ({
  protocol,
  isPrimary,
  override,
}) => {
  const { t } = useTranslation();
  const baseUrl = override?.baseUrl.trim() ?? '';
  const path = override?.path.trim() ?? '';
  return (
    <span className={styles.tooltip}>
      <span className={styles.tooltipTitle}>
        {endpointProtocolLabel(t, protocol)}
      </span>
      {isPrimary === undefined ? null : (
        <span className={styles.tooltipMeta}>
          {isPrimary
            ? t('plugins.accounts.custom.endpointsModal.primaryTag')
            : t('plugins.accounts.custom.endpointsBadge.custom')}
        </span>
      )}
      {baseUrl ? (
        <span className={styles.tooltipOverride}>
          {t('plugins.accounts.custom.endpointsBadge.baseUrl', { url: baseUrl })}
        </span>
      ) : null}
      {path ? (
        <span className={styles.tooltipOverride}>
          {t('plugins.accounts.custom.endpointsBadge.path', { path })}
        </span>
      ) : null}
    </span>
  );
};

interface EndpointProtocolBadgesProps {
  protocols: readonly CustomChannelProtocol[];
  /** Custom channels: the channel's primary protocol (default endpoint). */
  primaryProtocol?: CustomChannelProtocol;
  /** Custom channel endpoint overrides, surfaced inside the tooltips. */
  overrides?: readonly CustomChannelEndpointOverride[];
  /** Makes the badge strip a button that opens the endpoint dialog. */
  onActivate?: () => void;
  activateLabel?: string;
  className?: string;
}

/**
 * Renders only the protocols a channel actually supports; unsupported protocols
 * are never shown greyed out.
 */
const EndpointProtocolBadges: React.FC<EndpointProtocolBadgesProps> = ({
  protocols,
  primaryProtocol,
  overrides,
  onActivate,
  activateLabel,
  className,
}) => {
  if (protocols.length === 0) {
    return <span className={styles.placeholder}>—</span>;
  }

  const badges = protocols.map((protocol) => {
    const isPrimary = primaryProtocol === undefined
      ? undefined
      : protocol === primaryProtocol;
    return (
      <Tooltip
        key={protocol}
        trigger={['hover', 'focus']}
        title={(
          <ProtocolTooltipContent
            protocol={protocol}
            isPrimary={isPrimary}
            override={overrides?.find((entry) => entry.protocol === protocol)}
          />
        )}
      >
        <span
          className={styles.badgeWrap}
          tabIndex={onActivate ? undefined : 0}
        >
          <EndpointProtocolBadge protocol={protocol} />
        </span>
      </Tooltip>
    );
  });

  if (!onActivate) {
    return (
      <span className={`${styles.badgeList} ${className ?? ''}`}>{badges}</span>
    );
  }

  return (
    <button
      type="button"
      className={`${styles.badgeButton} ${className ?? ''}`}
      aria-label={activateLabel}
      aria-haspopup="dialog"
      onClick={(event) => {
        event.stopPropagation();
        onActivate();
      }}
    >
      {badges}
    </button>
  );
};

export default EndpointProtocolBadges;
