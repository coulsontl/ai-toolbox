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

export interface AgentPageNoticesProps {
  description: string;
  language: string;
  /** Abnormal takeover states only; `takeover_applied` renders no line. */
  takeoverWarning: AgentTakeoverStatus | null;
  warnings: AgentDiagnosticNotice[];
  errors: AgentDiagnosticNotice[];
  agentEnabled: boolean;
}

/**
 * The compact notice stack under the page header:
 *
 * - manifest description
 * - abnormal takeover state (the normal applied state is owned by the card tag)
 * - `warning` diagnostics as text lines
 * - disabled-agent alert
 * - `error` diagnostics as alerts
 *
 * Warnings are one-line facts, not banners: a full-width Alert would push the
 * provider list down the page for a sentence that belongs to the description.
 */
const AgentPageNotices: React.FC<AgentPageNoticesProps> = ({
  description,
  language,
  takeoverWarning,
  warnings,
  errors,
  agentEnabled,
}) => {
  const { t } = useTranslation();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);

  return (
    <>
      {description ? (
        <div
          style={{
            fontSize: 12,
            color: 'var(--color-text-secondary)',
            borderLeft: '2px solid var(--color-border)',
            paddingLeft: 8,
            marginTop: -12,
            marginBottom: takeoverWarning || warnings.length > 0 ? 8 : 16,
          }}
        >
          {description}
        </div>
      ) : null}

      {takeoverWarning ? (
        <Text type="warning" style={{ display: 'block', fontSize: 12, marginBottom: 12 }}>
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
        if (!text) {
          return null;
        }
        return (
          <Text
            key={`${notice.code}:${index}`}
            type="warning"
            style={{ display: 'block', fontSize: 12, marginBottom: 12 }}
          >
            <WarningOutlined style={{ marginRight: 6 }} />
            {text}
          </Text>
        );
      })}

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
