import React from 'react';
import { Tooltip } from '@/ui';
import { Google } from '@lobehub/icons';
import {
  Binary,
  Boxes,
  BrainCircuit,
  Captions,
  Clapperboard,
  GitBranch,
  ImagePlus,
  Languages,
  Layers3,
  ListOrdered,
  Video,
  Volume2,
  WandSparkles,
} from 'lucide-react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import type {
  CustomChannelEndpointOverride,
  CustomChannelProtocol,
} from '@/services';
import {
  ENDPOINT_PROTOCOL_BADGE_LIMIT,
  summarizeEndpointProtocolBadges,
  type CustomChannelProtocolGroupId,
} from '../utils/customChannelHelpers';
import styles from './EndpointProtocolBadges.module.less';

const PROTOCOL_BADGE_CLASS: Record<CustomChannelProtocol, string> = {
  'openai-chat': styles.badgeChat,
  'openai-responses': styles.badgeResponses,
  anthropic: styles.badgeAnthropic,
  gemini: styles.badgeGemini,
  'openai-embeddings': styles.badgeEmbedding,
  'jina-embeddings': styles.badgeEmbedding,
  'gemini-embeddings': styles.badgeEmbedding,
  'jina-rerank': styles.badgeRerank,
  'typesafe-systemone': styles.badgeDecision,
  'openai-decisions': styles.badgeDecision,
  'openai-image-generation': styles.badgeImage,
  'openai-image-edit': styles.badgeImage,
  'openai-video': styles.badgeVideo,
  'seedance-video': styles.badgeVideo,
  'openai-audio-speech': styles.badgeAudio,
  'openai-audio-transcriptions': styles.badgeAudio,
  'openai-audio-translations': styles.badgeAudio,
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
    case 'openai-embeddings':
      return t('plugins.accounts.custom.protocol.openaiEmbeddings');
    case 'jina-embeddings':
      return t('plugins.accounts.custom.protocol.jinaEmbeddings');
    case 'gemini-embeddings':
      return t('plugins.accounts.custom.protocol.geminiEmbeddings');
    case 'jina-rerank':
      return t('plugins.accounts.custom.protocol.jinaRerank');
    case 'typesafe-systemone':
      return t('plugins.accounts.custom.protocol.typesafeSystemone');
    case 'openai-decisions':
      return t('plugins.accounts.custom.protocol.openaiDecisions');
    case 'openai-image-generation':
      return t('plugins.accounts.custom.protocol.openaiImageGeneration');
    case 'openai-image-edit':
      return t('plugins.accounts.custom.protocol.openaiImageEdit');
    case 'openai-video':
      return t('plugins.accounts.custom.protocol.openaiVideo');
    case 'seedance-video':
      return t('plugins.accounts.custom.protocol.seedanceVideo');
    case 'openai-audio-speech':
      return t('plugins.accounts.custom.protocol.openaiAudioSpeech');
    case 'openai-audio-transcriptions':
      return t('plugins.accounts.custom.protocol.openaiAudioTranscriptions');
    case 'openai-audio-translations':
      return t('plugins.accounts.custom.protocol.openaiAudioTranslations');
    default:
      return protocol;
  }
}

/** Localized capability group heading for grouped protocol selectors. */
export function endpointProtocolGroupLabel(
  t: TFunction,
  group: CustomChannelProtocolGroupId,
): string {
  switch (group) {
    case 'chat':
      return t('plugins.accounts.custom.protocolGroup.chat');
    case 'embedding':
      return t('plugins.accounts.custom.protocolGroup.embedding');
    case 'rerank':
      return t('plugins.accounts.custom.protocolGroup.rerank');
    case 'decision':
      return t('plugins.accounts.custom.protocolGroup.decision');
    case 'image':
      return t('plugins.accounts.custom.protocolGroup.image');
    case 'video':
      return t('plugins.accounts.custom.protocolGroup.video');
    case 'audio':
      return t('plugins.accounts.custom.protocolGroup.audio');
    default:
      return group;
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

const LUCIDE_ICON_PROPS = {
  size: 14,
  strokeWidth: 1.9,
  'aria-hidden': true,
} as const;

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
    case 'openai-embeddings':
      return <Binary {...LUCIDE_ICON_PROPS} />;
    case 'jina-embeddings':
      return <Layers3 {...LUCIDE_ICON_PROPS} />;
    case 'gemini-embeddings':
      return <Boxes {...LUCIDE_ICON_PROPS} />;
    case 'jina-rerank':
      return <ListOrdered {...LUCIDE_ICON_PROPS} />;
    case 'typesafe-systemone':
      return <BrainCircuit {...LUCIDE_ICON_PROPS} />;
    case 'openai-decisions':
      return <GitBranch {...LUCIDE_ICON_PROPS} />;
    case 'openai-image-generation':
      return <ImagePlus {...LUCIDE_ICON_PROPS} />;
    case 'openai-image-edit':
      return <WandSparkles {...LUCIDE_ICON_PROPS} />;
    case 'openai-video':
      return <Video {...LUCIDE_ICON_PROPS} />;
    case 'seedance-video':
      return <Clapperboard {...LUCIDE_ICON_PROPS} />;
    case 'openai-audio-speech':
      return <Volume2 {...LUCIDE_ICON_PROPS} />;
    case 'openai-audio-transcriptions':
      return <Captions {...LUCIDE_ICON_PROPS} />;
    case 'openai-audio-translations':
      return <Languages {...LUCIDE_ICON_PROPS} />;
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

interface EndpointOverflowTooltipContentProps {
  protocols: readonly CustomChannelProtocol[];
  primaryProtocol?: CustomChannelProtocol;
  overrides?: readonly CustomChannelEndpointOverride[];
}

/** Overflow tooltip lists every configured endpoint, not only the hidden ones. */
const EndpointOverflowTooltipContent: React.FC<EndpointOverflowTooltipContentProps> = ({
  protocols,
  primaryProtocol,
  overrides,
}) => {
  const { t } = useTranslation();
  return (
    <span className={styles.tooltipList}>
      <span className={styles.tooltipListTitle}>
        {t('plugins.accounts.custom.endpointsBadge.allConfigured', {
          count: protocols.length,
        })}
      </span>
      {protocols.map((protocol) => (
        <span key={protocol} className={styles.tooltipListItem}>
          <ProtocolTooltipContent
            protocol={protocol}
            isPrimary={primaryProtocol === undefined
              ? undefined
              : protocol === primaryProtocol}
            override={overrides?.find((entry) => entry.protocol === protocol)}
          />
        </span>
      ))}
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
  /** Badge slots before the strip collapses the tail into a `+N` chip. */
  maxVisibleBadges?: number;
  className?: string;
}

/**
 * Renders only the protocols a channel actually supports; unsupported protocols
 * are never shown greyed out. Long strips collapse to a fixed slot count with a
 * `+N` chip whose tooltip lists every configured endpoint.
 */
const EndpointProtocolBadges: React.FC<EndpointProtocolBadgesProps> = ({
  protocols,
  primaryProtocol,
  overrides,
  onActivate,
  activateLabel,
  maxVisibleBadges = ENDPOINT_PROTOCOL_BADGE_LIMIT,
  className,
}) => {
  const { t } = useTranslation();
  if (protocols.length === 0) {
    return <span className={styles.placeholder}>—</span>;
  }

  const summary = summarizeEndpointProtocolBadges(protocols, maxVisibleBadges);

  const badges = summary.visible.map((protocol) => {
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

  if (summary.collapsed) {
    badges.push(
      <Tooltip
        key="endpoint-overflow"
        trigger={['hover', 'focus']}
        title={(
          <EndpointOverflowTooltipContent
            protocols={protocols}
            primaryProtocol={primaryProtocol}
            overrides={overrides}
          />
        )}
      >
        <span
          className={styles.badgeWrap}
          tabIndex={onActivate ? undefined : 0}
        >
          <span
            className={styles.overflowBadge}
            role="img"
            aria-label={t('plugins.accounts.custom.endpointsBadge.allConfigured', {
              count: protocols.length,
            })}
          >
            {`+${summary.overflowCount}`}
          </span>
        </span>
      </Tooltip>,
    );
  }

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
