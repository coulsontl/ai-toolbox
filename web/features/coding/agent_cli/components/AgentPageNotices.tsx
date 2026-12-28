import React from 'react';
import { Alert, Typography } from '@/ui';
import { WarningOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { applyPublicUrl } from '@/utils/publicUrl';
import type {
  AgentDiagnosticNotice,
  AgentTakeoverStatus,
} from '@/services/pluginAgentsApi';
import { localizedNoticeText, takeoverStateLabel } from '../utils/agentDiagnostics';

const { Text } = Typography;

export interface AgentHeaderHintProps {
  description: string;
  language: string;
  /** Abnormal takeover states only; `takeover_applied` renders no line. */
  takeoverWarning: AgentTakeoverStatus | null;
  warnings: AgentDiagnosticNotice[];
}

/**
 * Whether the page-header hint has anything to render. Callers check this
 * before passing `<AgentHeaderHint />` to `CodingPageHeader.hint` so an empty
 * hint never draws the wrapper's left rule.
 */
export function hasAgentHeaderHint({
  description,
  takeoverWarning,
  warnings,
  language,
}: AgentHeaderHintProps): boolean {
  return (
    description.trim() !== ''
    || takeoverWarning !== null
    || warnings.some((notice) => localizedNoticeText(notice.message, language).trim() !== '')
  );
}

/**
 * Lightweight lines rendered inside `CodingPageHeader.hint`:
 *
 * - manifest description
 * - abnormal takeover state (the normal applied state is owned by the card tag)
 * - `warning` diagnostics as text lines
 *
 * `CodingPageHeader.hint` owns the frame and spacing. Warnings are one-line
 * facts, not banners: a full-width Alert would push the provider list down the
 * page for a sentence that belongs to the description.
 */
export const AgentHeaderHint: React.FC<AgentHeaderHintProps> = ({
  description,
  language,
  takeoverWarning,
  warnings,
}) => {
  const { t } = useTranslation();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);

  return (
    <>
      {description.trim() !== '' ? <div>{description}</div> : null}

      {takeoverWarning ? (
        <Text type="warning" style={{ display: 'block', fontSize: 12 }}>
          <WarningOutlined style={{ marginRight: 6 }} />
          {[
            takeoverStateLabel(takeoverWarning.state, t),
            takeoverWarning.baseOrigin
              ? `${t('agentCli.gatewayOrigin')}: ${applyPublicUrl(takeoverWarning.baseOrigin, publicUrl)}`
              : '',
            takeoverWarning.model
              ? `${t('agentCli.defaultModel')}: ${takeoverWarning.model}`
              : '',
            takeoverWarning.message ?? '',
          ].filter(Boolean).join(' · ')}
        </Text>
      ) : null}

      {warnings.map((notice, index) => {
        const text = localizedNoticeText(notice.message, language);
        if (text.trim() === '') {
          return null;
        }
        return (
          <Text
            key={`${notice.code}:${index}`}
            type="warning"
            style={{ display: 'block', fontSize: 12 }}
          >
            <WarningOutlined style={{ marginRight: 6 }} />
            {text}
          </Text>
        );
      })}
    </>
  );
};

export interface AgentPageNoticesProps {
  language: string;
  errors: AgentDiagnosticNotice[];
  agentEnabled: boolean;
}

/**
 * Page-level `<Alert>` banners under the page header: the disabled-agent alert
 * and `error` diagnostics. Lightweight header lines (description, abnormal
 * takeover state, `warning` diagnostics) live in `AgentHeaderHint` through
 * `CodingPageHeader.hint`.
 */
const AgentPageNotices: React.FC<AgentPageNoticesProps> = ({
  language,
  errors,
  agentEnabled,
}) => {
  const { t } = useTranslation();

  return (
    <>
      {!agentEnabled ? (
        <Alert type="warning" showIcon style={{ marginBottom: 16 }} message={t('agentCli.disabled')} />
      ) : null}

      {errors.map((notice, index) => {
        const title = localizedNoticeText(notice.title, language);
        const descriptionText = localizedNoticeText(notice.message, language);
        return (
          <Alert
            key={`${notice.code}:${index}`}
            type={notice.level === 'warning' ? 'warning' : 'error'}
            showIcon
            style={{ marginBottom: 16 }}
            message={title || descriptionText || t('agentCli.pluginNotice')}
            description={title ? descriptionText : undefined}
          />
        );
      })}
    </>
  );
};

export default AgentPageNotices;
