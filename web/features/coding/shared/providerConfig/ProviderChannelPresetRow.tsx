import React from 'react';
import { useTranslation } from 'react-i18next';
import { Form, Select, Typography } from '@/ui';
import {
  getGatewayProviderProfilesVersion,
  subscribeGatewayProviderProfiles,
  type GatewayProviderEndpointProfile,
  type GatewayProviderProfile,
  type GatewayProviderToolKey,
} from '@/features/coding/shared/gateway/providerProfiles';
import {
  DEFAULT_CHANNEL_PRESET_TOOL,
  buildChannelPresetOptions,
} from './providerChannelPresets';
import styles from './ProviderChannelPresetRow.module.less';

const { Text } = Typography;

export interface ProviderChannelPresetRowProps {
  /** Selected endpoint key; `CUSTOM_PROVIDER_ENDPOINT_KEY` means Custom. */
  value: string;
  onChange: (selectionKey: string) => void;
  /** Right-hand protocol Select, passed as `<Form.Item name="..." noStyle>`. */
  protocolControl?: React.ReactNode;
  disabled?: boolean;
  label?: string;
  customLabel?: string;
  /** Helper text; pass `null` to hide it. */
  hint?: React.ReactNode;
  required?: boolean;
  tool?: GatewayProviderToolKey;
  includeGatewayOnly?: boolean;
  filterEndpoint?: (
    endpoint: GatewayProviderEndpointProfile,
    profile: GatewayProviderProfile,
  ) => boolean;
}

/**
 * Shared "built-in channel + protocol" form row for config-file CLI provider
 * dialogs. The channel Select is controlled by the caller (`value`/`onChange`)
 * and follows the gateway provider profile catalog as it loads or refreshes.
 */
const ProviderChannelPresetRow: React.FC<ProviderChannelPresetRowProps> = ({
  value,
  onChange,
  protocolControl,
  disabled = false,
  label,
  customLabel,
  hint,
  required = false,
  tool = DEFAULT_CHANNEL_PRESET_TOOL,
  includeGatewayOnly = false,
  filterEndpoint,
}) => {
  const { t } = useTranslation();
  const gatewayProviderProfilesVersion = React.useSyncExternalStore(
    subscribeGatewayProviderProfiles,
    getGatewayProviderProfilesVersion,
    getGatewayProviderProfilesVersion,
  );

  const resolvedLabel = label ?? t('common.provider.providerProfile');
  const resolvedCustomLabel = customLabel ?? t('common.provider.providerProfileCustom');
  const channelOptions = React.useMemo(
    () => buildChannelPresetOptions(resolvedCustomLabel, {
      tool,
      includeGatewayOnly,
      filterEndpoint,
    }),
    // The catalog version is the refresh signal for the async/cached profile list.
    [gatewayProviderProfilesVersion, resolvedCustomLabel, tool, includeGatewayOnly, filterEndpoint],
  );

  const resolvedHint = hint === null
    ? null
    : hint ?? t('common.provider.providerProfileHelp');
  const extra = resolvedHint === null
    ? undefined
    : typeof resolvedHint === 'string'
      ? <Text type="secondary" style={{ fontSize: 12 }}>{resolvedHint}</Text>
      : resolvedHint;

  const channelSelect = (
    <Select
      showSearch
      optionFilterProp="label"
      options={channelOptions}
      value={value}
      onChange={(nextValue: string) => onChange(nextValue)}
      disabled={disabled}
    />
  );

  return (
    <Form.Item
      label={resolvedLabel}
      required={required}
      extra={extra}
    >
      {protocolControl ? (
        <div className={styles.row}>
          {channelSelect}
          {protocolControl}
        </div>
      ) : channelSelect}
    </Form.Item>
  );
};

export default ProviderChannelPresetRow;
