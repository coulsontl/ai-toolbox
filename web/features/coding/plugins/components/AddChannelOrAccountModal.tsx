import React from 'react';
import { Input, Modal, Tooltip } from 'antd';
import { ChevronRight, Plus, Search, Store } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import type { CustomChannelView, PluginProviderRow } from '@/services';
import {
  filterAddChannelPickerItems,
  isPluginProviderLoginDisabled,
  type AddChannelPickerCategory,
} from '../utils/addChannelPickerHelpers';
import { getCustomChannelOrigin } from '../utils/customChannelHelpers';
import PluginIcon from './PluginIcon';
import styles from './AddChannelOrAccountModal.module.less';

interface AddChannelOrAccountModalProps {
  open: boolean;
  providers: readonly PluginProviderRow[];
  customChannels: readonly CustomChannelView[];
  accountCountByProvider: Readonly<Record<string, number>>;
  /** False when no enabled provider plugin exists; the plugin section then points at the market. */
  hasProviderPlugins: boolean;
  onClose: () => void;
  onSelectPlugin: (provider: PluginProviderRow) => void;
  onSelectTemplate: (presetId: string) => void;
  onCreateBlankCustom: () => void;
  onSelectCustomChannel: (channel: CustomChannelView) => void;
  onBrowseMarket: () => void;
}

type PickerSectionCategory = Exclude<AddChannelPickerCategory, 'all'>;

const AddChannelOrAccountModal: React.FC<AddChannelOrAccountModalProps> = ({
  open,
  providers,
  customChannels,
  accountCountByProvider,
  hasProviderPlugins,
  onClose,
  onSelectPlugin,
  onSelectTemplate,
  onCreateBlankCustom,
  onSelectCustomChannel,
  onBrowseMarket,
}) => {
  const { t } = useTranslation();
  const [category, setCategory] = React.useState<AddChannelPickerCategory>('all');
  const [search, setSearch] = React.useState('');

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setCategory('all');
    setSearch('');
  }, [open]);

  const filtered = React.useMemo(
    () => filterAddChannelPickerItems({
      providers,
      customChannels,
      accountCountByProvider,
      search,
      category,
    }),
    [accountCountByProvider, category, customChannels, providers, search],
  );

  const trimmedSearch = search.trim();
  const hasSearch = trimmedSearch !== '';
  const createCustomSearchText = [
    t('plugins.accounts.picker.createCustom'),
    t('plugins.accounts.picker.createCustomHint'),
  ].join(' ').toLowerCase();
  const showCreateCustomCard = !hasSearch
    || createCustomSearchText.includes(trimmedSearch.toLowerCase());

  const showPluginsSection = filtered.showPlugins
    && (filtered.filteredProviders.length > 0 || (!hasSearch && !hasProviderPlugins));
  const showTemplatesSection = filtered.showTemplates
    && filtered.filteredPresets.length > 0;
  const showExistingSection = filtered.showExisting
    && (filtered.filteredCustomChannels.length > 0 || !hasSearch || showCreateCustomCard);
  const hasVisibleSection = showPluginsSection
    || showTemplatesSection
    || showExistingSection;

  const categoryTabs: Array<{
    key: AddChannelPickerCategory;
    label: string;
    count: number;
  }> = [
    {
      key: 'all',
      label: t('plugins.accounts.picker.category.all'),
      count: filtered.counts.all,
    },
    {
      key: 'plugin',
      label: t('plugins.accounts.picker.category.plugin'),
      count: filtered.counts.plugin,
    },
    {
      key: 'template',
      label: t('plugins.accounts.picker.category.template'),
      count: filtered.counts.template,
    },
    {
      key: 'existing',
      label: t('plugins.accounts.picker.category.existing'),
      count: filtered.counts.existing,
    },
  ];

  const renderSectionHeader = (
    title: string,
    count: number,
    sectionCategory: PickerSectionCategory,
  ) => (
    <div className={styles.sectionHeader}>
      <h3 className={styles.sectionTitle}>
        <span>{title}</span>
        <span className={styles.sectionCount}>{count}</span>
      </h3>
      {category === 'all' ? (
        <button
          type="button"
          className={styles.linkButton}
          onClick={() => setCategory(sectionCategory)}
        >
          {t('plugins.accounts.picker.onlyThisCategory')}
        </button>
      ) : (
        <button
          type="button"
          className={styles.linkButton}
          onClick={() => setCategory('all')}
        >
          {t('plugins.accounts.picker.viewAll')}
        </button>
      )}
    </div>
  );

  const providerSubtitle = (
    accountCount: number,
    disabled: boolean,
  ): string => {
    if (disabled) {
      return t('plugins.accounts.picker.pluginSingleSignedIn');
    }
    if (accountCount === 0) {
      return t('plugins.accounts.picker.pluginUnsigned');
    }
    return t('plugins.accounts.picker.pluginAccountCount', { count: accountCount });
  };

  return (
    <Modal
      open={open}
      width="min(860px, 92vw)"
      footer={null}
      title={t('plugins.accounts.picker.title')}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.toolbar}>
          <div className={styles.categoryTabs}>
            {categoryTabs.map((tab) => (
              <button
                key={tab.key}
                type="button"
                className={`${styles.categoryTab} ${
                  category === tab.key ? styles.categoryTabActive : ''
                }`}
                aria-pressed={category === tab.key}
                onClick={() => setCategory(tab.key)}
              >
                <span>{tab.label}</span>
                <span className={styles.categoryCount}>{tab.count}</span>
              </button>
            ))}
          </div>
          <Input
            allowClear
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            prefix={<Search size={14} aria-hidden="true" />}
            placeholder={t('plugins.accounts.picker.searchPlaceholder')}
            className={styles.searchInput}
          />
        </div>

        <div className={styles.body}>
          {showPluginsSection ? (
            <section className={styles.section}>
              {renderSectionHeader(
                t('plugins.accounts.picker.category.plugin'),
                filtered.counts.plugin,
                'plugin',
              )}
              {filtered.filteredProviders.length > 0 ? (
                <div className={styles.grid}>
                  {filtered.filteredProviders.map((provider) => {
                    const accountCount = accountCountByProvider[provider.id] ?? 0;
                    const disabled = isPluginProviderLoginDisabled(provider, accountCount);
                    const displayName = provider.name || provider.id;
                    const subtitle = providerSubtitle(accountCount, disabled);
                    return (
                      <Tooltip
                        key={provider.id}
                        title={disabled ? t('plugins.accounts.singleAccountHint') : ''}
                      >
                        <span className={styles.cardSlot}>
                          <button
                            type="button"
                            className={styles.card}
                            disabled={disabled}
                            onClick={() => onSelectPlugin(provider)}
                          >
                            <PluginIcon
                              icon={provider.icon}
                              name={displayName}
                              size={28}
                            />
                            <span className={styles.cardBody}>
                              <span className={styles.cardTitle} title={displayName}>
                                {displayName}
                              </span>
                              <span className={styles.cardSubtitle} title={subtitle}>
                                {subtitle}
                              </span>
                            </span>
                            <ChevronRight
                              size={14}
                              className={styles.cardChevron}
                              aria-hidden="true"
                            />
                          </button>
                        </span>
                      </Tooltip>
                    );
                  })}
                </div>
              ) : (
                <div className={styles.pluginEmpty}>
                  <span>{t('plugins.accounts.picker.noProviderPlugins')}</span>
                  <button
                    type="button"
                    className={styles.linkButton}
                    onClick={onBrowseMarket}
                  >
                    <Store size={13} aria-hidden="true" />
                    <span>{t('plugins.accounts.picker.goToMarket')}</span>
                  </button>
                </div>
              )}
            </section>
          ) : null}

          {showTemplatesSection ? (
            <section className={styles.section}>
              {renderSectionHeader(
                t('plugins.accounts.picker.category.template'),
                filtered.counts.template,
                'template',
              )}
              <div className={styles.grid}>
                {filtered.filteredPresets.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    className={styles.card}
                    onClick={() => onSelectTemplate(preset.id)}
                  >
                    <PluginIcon name={preset.label} size={28} />
                    <span className={styles.cardBody}>
                      <span className={styles.cardTitle} title={preset.label}>
                        {preset.label}
                      </span>
                      <span
                        className={styles.cardSubtitle}
                        title={t('plugins.accounts.picker.useTemplate')}
                      >
                        {t('plugins.accounts.picker.useTemplate')}
                      </span>
                    </span>
                    <ChevronRight
                      size={14}
                      className={styles.cardChevron}
                      aria-hidden="true"
                    />
                  </button>
                ))}
              </div>
            </section>
          ) : null}

          {showExistingSection ? (
            <section className={styles.section}>
              {renderSectionHeader(
                t('plugins.accounts.picker.category.existing'),
                filtered.counts.existing,
                'existing',
              )}
              <div className={styles.grid}>
                {showCreateCustomCard ? (
                  <button
                    type="button"
                    className={`${styles.card} ${styles.createCard}`}
                    onClick={onCreateBlankCustom}
                  >
                    <span className={styles.createIcon} aria-hidden="true">
                      <Plus size={16} />
                    </span>
                    <span className={styles.cardBody}>
                      <span className={styles.cardTitle}>
                        {t('plugins.accounts.picker.createCustom')}
                      </span>
                      <span className={styles.cardSubtitle}>
                        {t('plugins.accounts.picker.createCustomHint')}
                      </span>
                    </span>
                    <ChevronRight
                      size={14}
                      className={styles.cardChevron}
                      aria-hidden="true"
                    />
                  </button>
                ) : null}
                {filtered.filteredCustomChannels.map((channel) => {
                  const origin = getCustomChannelOrigin(channel.baseUrl);
                  const keyText = t('plugins.accounts.picker.customKeyCount', {
                    count: channel.apiKeys.length,
                  });
                  const subtitle = origin ? `${origin} · ${keyText}` : keyText;
                  return (
                    <button
                      key={channel.id}
                      type="button"
                      className={styles.card}
                      onClick={() => onSelectCustomChannel(channel)}
                    >
                      <PluginIcon name={channel.name} size={28} />
                      <span className={styles.cardBody}>
                        <span className={styles.cardTitle} title={channel.name}>
                          {channel.name}
                        </span>
                        <span className={styles.cardSubtitle} title={subtitle}>
                          {subtitle}
                        </span>
                      </span>
                      <ChevronRight
                        size={14}
                        className={styles.cardChevron}
                        aria-hidden="true"
                      />
                    </button>
                  );
                })}
              </div>
            </section>
          ) : null}

          {!hasVisibleSection ? (
            <div className={styles.empty}>
              <span className={styles.emptyIcon} aria-hidden="true">
                <Search size={16} />
              </span>
              <div className={styles.emptyTitle}>
                {t('plugins.accounts.picker.emptyTitle')}
              </div>
              <div className={styles.emptyDesc}>
                {t('plugins.accounts.picker.emptyDesc')}
              </div>
              <button
                type="button"
                className={styles.linkButton}
                onClick={onCreateBlankCustom}
              >
                <Plus size={13} aria-hidden="true" />
                <span>{t('plugins.accounts.picker.createCustom')}</span>
              </button>
            </div>
          ) : null}
        </div>
      </div>
    </Modal>
  );
};

export default AddChannelOrAccountModal;
