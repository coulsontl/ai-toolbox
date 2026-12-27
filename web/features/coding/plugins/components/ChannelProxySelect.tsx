import React from 'react';
import { Select } from '@/ui';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import type {
  ProxyProfile,
  ProxyProtocol,
  ProxySelection,
  ProxySelectionMode,
} from '@/services';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import {
  formatProxyAddress,
  selectEnabledProxyProfiles,
  selectProxySelectionModes,
} from '@/features/settings/utils/proxyPoolHelpers';
import styles from './ChannelProxySelect.module.less';

export type ChannelProxyContext =
  | 'custom-channel'
  | 'plugin-channel'
  | 'plugin-account'
  | 'login'
  | 'task-captcha'
  | 'task';

interface ChannelProxySelectProps {
  value?: ProxySelection | null;
  onChange: (next: ProxySelection) => void;
  context: ChannelProxyContext;
  disabled?: boolean;
  className?: string;
  /** Shared profile list from a parent drawer; omit to self-load. */
  profiles?: ProxyProfile[];
  profilesLoading?: boolean;
  profilesLoadFailed?: boolean;
  /** Restrict selectable modes; omitted means every mode. */
  allowedModes?: readonly ProxySelectionMode[];
  /** Restrict the named-profile list; omitted means every protocol. */
  allowedProtocols?: readonly ProxyProtocol[];
}

/**
 * Shared proxy selector for channels, plugin accounts and login attempts.
 *
 * Mode choices are inherit / system / direct / named profile by default;
 * callers can narrow both the modes and the profile protocols. The named
 * profile list only shows enabled pool entries; an empty pool links straight
 * to the Network Proxy settings section.
 */
const ChannelProxySelect: React.FC<ChannelProxySelectProps> = ({
  value,
  onChange,
  context,
  disabled = false,
  className,
  profiles,
  profilesLoading,
  profilesLoadFailed,
  allowedModes,
  allowedProtocols,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const shouldSelfLoad = profiles === undefined;
  const {
    profiles: loadedProfiles,
    loading: hookLoading,
    loadFailed: hookLoadFailed,
  } = useProxyProfiles(shouldSelfLoad);

  const profileList = profiles ?? loadedProfiles;
  const loading = profilesLoading ?? hookLoading;
  const loadFailed = profilesLoadFailed ?? hookLoadFailed;

  const enabledProfiles = React.useMemo(
    () => selectEnabledProxyProfiles(profileList, allowedProtocols),
    [allowedProtocols, profileList],
  );
  const hasEnabledProfile = React.useMemo(
    () => profileList.some((profile) => profile.enabled),
    [profileList],
  );

  const selection = value ?? { mode: 'inherit' as ProxySelectionMode };
  const mode: ProxySelectionMode = selection.mode ?? 'inherit';
  const selectedProxyId = selection.proxyId ?? null;
  const selectedProfileAvailable = mode === 'profile'
    && Boolean(selectedProxyId)
    && enabledProfiles.some((profile) => profile.id === selectedProxyId);

  // Custom channels, plugin channels and scheduled tasks all inherit the app proxy.
  const inheritLabel = context === 'plugin-account'
    ? t('plugins.channelProxy.modeInheritChannel')
    : context === 'login'
      ? t('plugins.channelProxy.modeInheritLogin')
      : context === 'task-captcha'
        ? t('plugins.tasks.captcha.proxyModeInherit')
        : t('plugins.channelProxy.modeInheritApp');

  const modeChoices = React.useMemo(
    () => selectProxySelectionModes(allowedModes),
    [allowedModes],
  );

  const modeOptions = React.useMemo(
    () => modeChoices.map((modeChoice) => {
      switch (modeChoice) {
        case 'system':
          return { value: modeChoice, label: t('plugins.channelProxy.modeSystem') };
        case 'direct':
          return { value: modeChoice, label: t('plugins.channelProxy.modeDirect') };
        case 'profile':
          return {
            value: modeChoice,
            label: t('plugins.channelProxy.modeProfile'),
            disabled: enabledProfiles.length === 0,
          };
        case 'inherit':
        default:
          return { value: modeChoice, label: inheritLabel };
      }
    }),
    [enabledProfiles.length, inheritLabel, modeChoices, t],
  );

  const handleModeChange = (nextMode: ProxySelectionMode) => {
    if (nextMode === mode) {
      return;
    }
    if (nextMode === 'profile') {
      const nextProfileId = selectedProfileAvailable
        ? selectedProxyId
        : enabledProfiles[0]?.id;
      if (!nextProfileId) {
        return;
      }
      onChange({ mode: 'profile', proxyId: nextProfileId });
      return;
    }
    onChange({ mode: nextMode, proxyId: null });
  };

  return (
    <div className={[styles.root, className].filter(Boolean).join(' ')}>
      <div className={styles.controls}>
        <Select<ProxySelectionMode>
          value={mode}
          onChange={handleModeChange}
          options={modeOptions}
          disabled={disabled}
          loading={loading}
          className={styles.modeSelect}
          popupMatchSelectWidth={false}
          aria-label={t('plugins.channelProxy.modeLabel')}
        />
        {mode === 'profile' ? (
          <Select<string>
            value={selectedProfileAvailable ? selectedProxyId ?? undefined : undefined}
            onChange={(nextId) => onChange({ mode: 'profile', proxyId: nextId })}
            options={enabledProfiles.map((profile) => ({
              value: profile.id,
              label: t('plugins.channelProxy.profileOption', {
                name: profile.name?.trim() || profile.id,
                protocol: profile.protocol.toUpperCase(),
                address: formatProxyAddress(profile),
              }),
            }))}
            placeholder={t('plugins.channelProxy.proxyPlaceholder')}
            disabled={disabled || enabledProfiles.length === 0}
            loading={loading}
            className={styles.profileSelect}
            popupMatchSelectWidth={false}
            showSearch
            filterOption={(input, option) => String(option?.label ?? '')
              .toLowerCase()
              .includes(input.toLowerCase())}
            aria-label={t('plugins.channelProxy.proxyLabel')}
          />
        ) : null}
      </div>
      {mode === 'profile' && Boolean(selectedProxyId) && !selectedProfileAvailable ? (
        <span className={styles.warningHint} role="status">
          {t('plugins.channelProxy.missingCurrent')}
        </span>
      ) : null}
      {!loading && enabledProfiles.length === 0 ? (
        <span className={styles.emptyHint}>
          {loadFailed
            ? t('plugins.channelProxy.loadFailed')
            : hasEnabledProfile
              ? t('plugins.channelProxy.noCompatibleProfiles')
              : t('plugins.channelProxy.noProfiles')}
          {' '}
          <button
            type="button"
            className={styles.linkButton}
            disabled={disabled}
            onClick={() => navigate('/settings?section=network')}
          >
            {t('plugins.channelProxy.goToNetworkSettings')}
          </button>
        </span>
      ) : null}
    </div>
  );
};

export default ChannelProxySelect;
