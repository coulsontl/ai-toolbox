import React from 'react';
import { App, Dropdown, Select, Spin, Tooltip, type MenuProps } from '@/ui';
import {
  Bot,
  Check,
  Combine,
  Download,
  Layers,
  Loader2,
  MoreHorizontal,
  PanelsTopLeft,
  PlugZap,
  Puzzle,
  RefreshCw,
  Settings2,
  ShieldCheck,
  Star,
  Store,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { AppSearchInput } from '@/components/common/AppInput';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  getPluginMarketListings,
  installPlugin,
  listPluginMarkets,
  refreshPluginMarkets,
  type MarketPluginListing,
  type MarketSourceRecord,
  type PluginKind,
  type PluginSettings,
} from '@/services';
import { installPluginAgent } from '@/services/pluginAgentsApi';
import {
  formatPluginError,
  getPluginKindCategory,
  getPluginSummary,
  isChinaMirrorRegistry,
} from '../utils/pluginFormatters';
import {
  filterMarketListings,
  formatCompactCount,
  getMarketInstallSpec,
  getMarketListingKey,
  GITHUB_DISCOVER_MARKET_ID,
  isBuiltinMarketListing,
  MARKET_PAGE_SIZE,
  type MarketKindFilter,
} from '../utils/marketHelpers';
import {
  getCachedPluginMarketListings,
  invalidatePluginMarketListingsCache,
  loadPluginMarketListingsShared,
} from '../utils/marketCache';
import PluginIcon from './PluginIcon';
import PluginMarketDetailModal from './PluginMarketDetailModal';
import MarketRegistryModal from './MarketRegistryModal';
import styles from './PluginMarketView.module.less';

interface PluginMarketViewProps {
  refreshKey: number;
  /** Bumped when the backend refreshes markets in the background. */
  marketRefreshKey?: number;
  pluginSettings: PluginSettings | null;
  chinaMirrorBusy: boolean;
  onToggleChinaMirror: (enabled: boolean) => void;
  onDataChanged: () => Promise<void>;
  onListingCountChange: (count: number) => void;
  /** Tells the parent a manual market refresh finished so installed names reload. */
  onMarketsRefreshed?: () => void;
}

const PluginMarketView: React.FC<PluginMarketViewProps> = ({
  refreshKey,
  marketRefreshKey = 0,
  pluginSettings,
  chinaMirrorBusy,
  onToggleChinaMirror,
  onDataChanged,
  onListingCountChange,
  onMarketsRefreshed,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const [markets, setMarkets] = React.useState<MarketSourceRecord[]>([]);
  const [allListings, setAllListings] = React.useState<MarketPluginListing[]>(
    () => getCachedPluginMarketListings() ?? [],
  );
  const [loading, setLoading] = React.useState(
    () => getCachedPluginMarketListings() === null,
  );
  const [refreshing, setRefreshing] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [kindFilter, setKindFilter] = React.useState<MarketKindFilter>('all');
  const [marketFilter, setMarketFilter] = React.useState('all');
  const [searchInput, setSearchInput] = React.useState('');
  const [appliedSearch, setAppliedSearch] = React.useState('');
  const [includeNpmSearch, setIncludeNpmSearch] = React.useState(false);
  const [npmSearchListings, setNpmSearchListings] = React.useState<MarketPluginListing[]>([]);
  const [npmSearchQuery, setNpmSearchQuery] = React.useState('');
  const [npmSearching, setNpmSearching] = React.useState(false);
  const [installingPackage, setInstallingPackage] = React.useState<string | null>(null);
  const [registryOpen, setRegistryOpen] = React.useState(false);
  const [detailPackage, setDetailPackage] = React.useState<string | null>(null);
  const [visibleCount, setVisibleCount] = React.useState(MARKET_PAGE_SIZE);
  // Bumped when the empty state resets every filter and the full listing is
  // empty; state updates are batched, so requesting from the click handler
  // would still read the old filters.
  const [reloadToken, setReloadToken] = React.useState(0);
  const allListingsRequestIdRef = React.useRef(0);
  const npmSearchRequestIdRef = React.useRef(0);

  const loadMarkets = React.useCallback(async () => {
    try {
      const nextMarkets = await listPluginMarkets();
      setMarkets(nextMarkets);
    } catch (marketError) {
      setError(formatPluginError(marketError));
    }
  }, []);

  React.useEffect(() => {
    void loadMarkets();
  }, [loadMarkets, refreshKey, marketRefreshKey]);

  React.useEffect(() => {
    const timer = window.setTimeout(() => {
      setAppliedSearch(searchInput.trim());
    }, 400);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  React.useEffect(() => {
    if (marketFilter !== 'all' && !markets.some((market) => market.id === marketFilter)) {
      setMarketFilter('all');
    }
  }, [marketFilter, markets]);

  const loadAllListings = React.useCallback(async (force = false): Promise<boolean> => {
    const requestId = allListingsRequestIdRef.current + 1;
    allListingsRequestIdRef.current = requestId;
    // A cache hit resolves without a request; keep the current content visible
    // instead of flashing a loading overlay on mount or keep-alive reloads.
    if (force || getCachedPluginMarketListings() === null) {
      setLoading(true);
    }
    try {
      const nextListings = await loadPluginMarketListingsShared(force);
      if (allListingsRequestIdRef.current !== requestId) return true;
      setAllListings(nextListings);
      setError(null);
      return true;
    } catch (listingError) {
      if (allListingsRequestIdRef.current !== requestId) return false;
      setError(
        t('plugins.market.loadFailed', { error: formatPluginError(listingError) }),
      );
      return false;
    } finally {
      if (allListingsRequestIdRef.current === requestId) {
        setLoading(false);
      }
    }
  }, [t]);

  React.useEffect(() => {
    void loadAllListings();
  }, [loadAllListings, refreshKey, reloadToken, marketRefreshKey]);

  // npm online search is opt-in and debounced; the market listing itself is
  // already in `allListings`, so only this explicit path hits IPC.
  React.useEffect(() => {
    if (!includeNpmSearch || !appliedSearch) {
      npmSearchRequestIdRef.current += 1;
      setNpmSearchListings([]);
      setNpmSearchQuery('');
      setNpmSearching(false);
      return undefined;
    }
    const requestId = npmSearchRequestIdRef.current + 1;
    npmSearchRequestIdRef.current = requestId;
    setNpmSearching(true);
    void (async () => {
      try {
        const nextListings = await getPluginMarketListings({
          search: appliedSearch,
          kind: null,
          marketId: null,
          includeNpmSearch: true,
        });
        if (npmSearchRequestIdRef.current !== requestId) {
          return;
        }
        setNpmSearchListings(nextListings);
        setNpmSearchQuery(appliedSearch);
        setNpmSearching(false);
        setError(null);
      } catch (npmError) {
        if (npmSearchRequestIdRef.current !== requestId) {
          return;
        }
        setNpmSearching(false);
        setError(
          t('plugins.market.loadFailed', { error: formatPluginError(npmError) }),
        );
      }
    })();
    return () => {
      if (npmSearchRequestIdRef.current === requestId) {
        npmSearchRequestIdRef.current += 1;
      }
    };
  }, [appliedSearch, includeNpmSearch, marketRefreshKey, refreshKey, t]);

  const trimmedSearch = searchInput.trim();
  // Once the completed npm search matches the current input, its merged
  // listing already applied the text search (including npm hits), so only the
  // kind and market filters remain local.
  const useNpmSearchResults = includeNpmSearch
    && appliedSearch.length > 0
    && npmSearchQuery === trimmedSearch;
  const activeBaseListings = useNpmSearchResults ? npmSearchListings : allListings;

  const filteredListings = React.useMemo(
    () => (useNpmSearchResults
      ? filterMarketListings(npmSearchListings, {
        kind: kindFilter,
        marketId: marketFilter,
      })
      : filterMarketListings(allListings, {
        kind: kindFilter,
        marketId: marketFilter,
        search: searchInput,
      })),
    [
      allListings,
      kindFilter,
      marketFilter,
      npmSearchListings,
      searchInput,
      useNpmSearchResults,
    ],
  );

  // Every new result set (filter change, search, refresh) starts at the first
  // batch so a large market never renders hundreds of cards at once.
  React.useEffect(() => {
    setVisibleCount(MARKET_PAGE_SIZE);
  }, [filteredListings]);

  // The sidebar badge always reflects the full listing size so switching kind
  // tabs or market sources never makes it jump. Skip while the cold load is
  // still in flight or failed before any listing loaded.
  React.useEffect(() => {
    if (loading || (error !== null && allListings.length === 0)) {
      return;
    }
    onListingCountChange(allListings.length);
  }, [allListings.length, error, loading, onListingCountChange]);

  const handleMarketChanged = async () => {
    invalidatePluginMarketListingsCache();
    await Promise.all([loadMarkets(), loadAllListings(true)]);
    onMarketsRefreshed?.();
  };

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      await refreshPluginMarkets();
      invalidatePluginMarketListingsCache();
      await Promise.all([loadMarkets(), loadAllListings(true)]);
      onMarketsRefreshed?.();
      message.success(t('plugins.market.refreshed'));
    } catch (refreshError) {
      setError(
        t('plugins.market.loadFailed', { error: formatPluginError(refreshError) }),
      );
    } finally {
      setRefreshing(false);
    }
  };

  const handleInstall = async (listing: MarketPluginListing) => {
    setInstallingPackage(getMarketListingKey(listing));
    setError(null);
    try {
      if (listing.builtinAgentId) {
        await installPluginAgent(listing.builtinAgentId);
      } else {
        const marketId = isBuiltinMarketListing(listing)
          ? null
          : (listing.marketIds[0] ?? null);
        await installPlugin(getMarketInstallSpec(listing), marketId);
      }
      message.success(
        t('plugins.market.installSuccess', {
          name: listing.name || getMarketInstallSpec(listing),
        }),
      );
      // `onDataChanged` bumps refreshKey, which reloads the shared listing
      // fresh (including installed flags); skip a duplicate explicit load.
      invalidatePluginMarketListingsCache();
      await onDataChanged();
    } catch (installError) {
      setError(
        t('plugins.market.installFailed', { error: formatPluginError(installError) }),
      );
    } finally {
      setInstallingPackage(null);
    }
  };

  const marketDisplayName = (market: MarketSourceRecord) =>
    market.id === GITHUB_DISCOVER_MARKET_ID
      ? t('plugins.market.githubDiscoverSource')
      : market.name;

  const marketNameFor = (listing: MarketPluginListing) => {
    if (isBuiltinMarketListing(listing)) {
      return t('plugins.market.detail.builtinSource');
    }
    const name = listing.marketIds
      .map((marketId) => {
        if (marketId === GITHUB_DISCOVER_MARKET_ID) {
          return t('plugins.market.githubDiscoverSource');
        }
        const market = markets.find((item) => item.id === marketId);
        return market ? marketDisplayName(market) : undefined;
      })
      .find(Boolean);
    return name ?? (listing.community ? t('plugins.market.communitySource') : '');
  };

  const kindLabels: Record<MarketKindFilter, string> = {
    all: t('plugins.market.filter.all'),
    provider: t('plugins.market.filter.provider'),
    middleware: t('plugins.market.filter.middleware'),
    page: t('plugins.market.filter.page'),
    agent: t('plugins.market.filter.agent'),
    extension: t('plugins.market.filter.extension'),
  };

  const kindBadge = (kind: string) => {
    const category = getPluginKindCategory(kind);
    if (category === 'middleware') {
      return { text: t('plugins.kind.middleware'), category };
    }
    if (category === 'both') {
      return { text: t('plugins.kind.both'), category };
    }
    if (category === 'page') {
      return { text: t('plugins.kind.page'), category };
    }
    if (category === 'agent') {
      return { text: t('plugins.kind.agent'), category };
    }
    if (category === 'extension') {
      return { text: t('plugins.kind.extension'), category };
    }
    if (category === 'unknown') {
      return { text: t('plugins.kind.unknown'), category };
    }
    return { text: t('plugins.kind.provider'), category };
  };

  const kindIcon = (category: PluginKind) => {
    if (category === 'middleware') {
      return <Layers size={12} aria-hidden="true" />;
    }
    if (category === 'both') {
      return <Combine size={12} aria-hidden="true" />;
    }
    if (category === 'page') {
      return <PanelsTopLeft size={12} aria-hidden="true" />;
    }
    if (category === 'agent') {
      return <Bot size={12} aria-hidden="true" />;
    }
    if (category === 'extension') {
      return <Puzzle size={12} aria-hidden="true" />;
    }
    return <PlugZap size={12} aria-hidden="true" />;
  };

  const renderInstallControl = (listing: MarketPluginListing) => {
    const installing = installingPackage === getMarketListingKey(listing);
    if (listing.installed) {
      return (
        <span className={styles.installedLabel}>
          <Check size={13} aria-hidden="true" />
          {listing.installedVersion
            ? t('plugins.market.installedVersion', { version: listing.installedVersion })
            : t('plugins.market.installed')}
        </span>
      );
    }
    return (
      <button
        type="button"
        className={styles.installPill}
        disabled={installingPackage !== null}
        onClick={(event) => {
          event.stopPropagation();
          void handleInstall(listing);
        }}
      >
        {installing ? (
          <Loader2 size={13} className={styles.spin} aria-hidden="true" />
        ) : (
          <Download size={13} aria-hidden="true" />
        )}
        <span>
          {installing ? t('plugins.market.installing') : t('plugins.market.install')}
        </span>
      </button>
    );
  };

  const mirrorEnabled = isChinaMirrorRegistry(pluginSettings?.npmRegistry);
  const selectedMoreKeys = [
    ...(includeNpmSearch ? ['npm-search'] : []),
    ...(mirrorEnabled ? ['china-mirror'] : []),
  ];
  const moreMenuItems: MenuProps['items'] = [
    {
      key: 'npm-search',
      icon: (
        <Check
          size={14}
          className={includeNpmSearch ? undefined : styles.menuCheckHidden}
          aria-hidden="true"
        />
      ),
      label: t('plugins.market.includeNpmSearch'),
    },
    {
      key: 'china-mirror',
      icon: chinaMirrorBusy ? (
        <Loader2 size={14} className={styles.spin} aria-hidden="true" />
      ) : (
        <Check
          size={14}
          className={mirrorEnabled ? undefined : styles.menuCheckHidden}
          aria-hidden="true"
        />
      ),
      label: t('plugins.market.chinaMirror'),
      disabled: chinaMirrorBusy || !pluginSettings,
    },
    { type: 'divider', key: 'more-divider' },
    {
      key: 'manage-markets',
      icon: <Settings2 size={14} aria-hidden="true" />,
      label: t('plugins.market.manageMarkets'),
    },
  ];

  const handleMoreMenuClick: MenuProps['onClick'] = ({ key }) => {
    if (key === 'npm-search') {
      setIncludeNpmSearch((current) => !current);
      return;
    }
    if (key === 'china-mirror') {
      if (chinaMirrorBusy || !pluginSettings) return;
      onToggleChinaMirror(!mirrorEnabled);
      return;
    }
    if (key === 'manage-markets') {
      setRegistryOpen(true);
    }
  };

  const detailListing = React.useMemo(() => {
    if (!detailPackage) {
      return null;
    }
    const findListing = (candidates: MarketPluginListing[]) =>
      candidates.find((listing) => getMarketListingKey(listing) === detailPackage) ?? null;
    // Prefer the list currently backing the page so filter changes or a late
    // background refresh never close an open detail modal.
    return findListing(activeBaseListings) ?? findListing(allListings);
  }, [activeBaseListings, allListings, detailPackage]);
  const isBusy = loading || refreshing || npmSearching;
  const visibleListings = filteredListings.slice(0, visibleCount);
  const hasMoreListings = visibleCount < filteredListings.length;

  return (
    <div className={styles.view}>
      <div className={styles.toolbar}>
        <SegmentedTabs
          value={kindFilter}
          ariaLabel={t('plugins.market.detail.type')}
          options={(['all', 'provider', 'middleware', 'page', 'agent', 'extension'] as MarketKindFilter[]).map((key) => ({
            value: key,
            label: kindLabels[key],
          }))}
          onChange={setKindFilter}
        />

        <Select
          value={marketFilter}
          onChange={(value: string) => setMarketFilter(value)}
          className={styles.marketSelect}
          popupMatchSelectWidth={false}
          options={[
            { value: 'all', label: t('plugins.market.allMarkets') },
            ...markets.map((market) => ({
              value: market.id,
              label: market.enabled
                ? marketDisplayName(market)
                : `${marketDisplayName(market)}${t('plugins.market.marketDisabledSuffix')}`,
              disabled: !market.enabled,
            })),
          ]}
        />

        <AppSearchInput
          value={searchInput}
          onChange={setSearchInput}
          placeholder={t('plugins.market.searchPlaceholder')}
          ariaLabel={t('plugins.market.searchPlaceholder')}
          clearLabel={t('common.clearSearch')}
          className={styles.searchInput}
        />

        <Tooltip title={t('plugins.market.refresh')}>
          <button
            type="button"
            className={`${styles.iconButton} ${styles.refreshButton}`}
            aria-label={t('plugins.market.refresh')}
            disabled={loading || refreshing}
            onClick={() => void handleRefresh()}
          >
            <RefreshCw
              size={15}
              className={loading || refreshing ? styles.spin : undefined}
              aria-hidden="true"
            />
          </button>
        </Tooltip>

        <Tooltip title={t('common.more')}>
          <Dropdown
            trigger={['click']}
            placement="bottomRight"
            menu={{
              items: moreMenuItems,
              selectable: true,
              multiple: true,
              selectedKeys: selectedMoreKeys,
              onClick: handleMoreMenuClick,
            }}
          >
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('common.more')}
            >
              <MoreHorizontal size={16} aria-hidden="true" />
            </button>
          </Dropdown>
        </Tooltip>

        <span className={styles.totalLabel}>
          {t('plugins.market.count', { count: filteredListings.length })}
        </span>
      </div>

      {error ? (
        <div className={styles.errorNotice} role="alert">
          {error}
        </div>
      ) : null}

      {loading && allListings.length === 0 ? (
        <div className={styles.loading}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : (
        <Spin spinning={isBusy}>
          <div className={styles.results}>
            {filteredListings.length === 0 ? (
              <div className={styles.empty}>
                <span className={styles.emptyIcon}>
                  <Store size={20} aria-hidden="true" />
                </span>
                <div className={styles.emptyTitle}>{t('plugins.market.emptyTitle')}</div>
                <p className={styles.emptyDesc}>{t('plugins.market.emptyDesc')}</p>
                <div className={styles.emptyActions}>
                  <button
                    type="button"
                    className={styles.actionButton}
                    onClick={() => {
                      setSearchInput('');
                      setAppliedSearch('');
                      setKindFilter('all');
                      setMarketFilter('all');
                      setIncludeNpmSearch(false);
                      // With the full listing already cached, resetting filters
                      // restores it locally; only an empty full listing refetches.
                      if (allListings.length === 0) {
                        invalidatePluginMarketListingsCache();
                        setReloadToken((current) => current + 1);
                      }
                    }}
                  >
                    <RefreshCw size={14} aria-hidden="true" />
                    <span>{t('common.refresh')}</span>
                  </button>
                </div>
              </div>
            ) : (
              <>
                <div className={styles.grid}>
                  {visibleListings.map((listing) => {
                    const listingKey = getMarketListingKey(listing);
                    const summary = getPluginSummary(listing.summary, i18n.language)
                      || listing.description;
                    const marketName = marketNameFor(listing);
                    const kind = kindBadge(listing.kind);
                    return (
                      <article
                        key={listingKey}
                        className={styles.card}
                        role="button"
                        tabIndex={0}
                        aria-label={listing.name || listingKey}
                        onClick={() => setDetailPackage(listingKey)}
                        onKeyDown={(event) => {
                          if (event.target !== event.currentTarget) {
                            return;
                          }
                          if (event.key === 'Enter' || event.key === ' ') {
                            event.preventDefault();
                            setDetailPackage(listingKey);
                          }
                        }}
                      >
                        <header className={styles.cardTop}>
                          <span className={styles.cardIcon}>
                            <PluginIcon
                              icon={listing.icon}
                              name={listing.name || listingKey}
                            />
                          </span>
                          <div className={styles.cardHeading}>
                            <span className={styles.name} title={listing.name || listingKey}>
                              {listing.name || listingKey}
                            </span>
                            <span className={styles.sourceRow}>
                              {isBuiltinMarketListing(listing) ? (
                                <span className={styles.builtinTag}>
                                  {t('plugins.source.builtin')}
                                </span>
                              ) : listing.community ? (
                                <>
                                  <ShieldCheck
                                    size={12}
                                    className={styles.communityIcon}
                                    aria-hidden="true"
                                  />
                                  <span className={styles.communityText}>
                                    {t('plugins.market.communitySource')}
                                  </span>
                                </>
                              ) : listing.unverified ? (
                                <>
                                  <span className={styles.sourceText}>
                                    {listing.owner || t('plugins.market.githubDiscoverSource')}
                                  </span>
                                  <Tooltip title={t('plugins.market.unverifiedTooltip')}>
                                    <span className={styles.unverifiedTag}>
                                      {t('plugins.market.unverifiedTag')}
                                    </span>
                                  </Tooltip>
                                </>
                              ) : (
                                <span className={styles.sourceText}>{marketName}</span>
                              )}
                            </span>
                          </div>
                          <div
                            className={styles.cardAction}
                            onClick={(event) => event.stopPropagation()}
                          >
                            {renderInstallControl(listing)}
                          </div>
                        </header>

                        <p className={styles.summary}>
                          {summary || listingKey}
                        </p>

                        <footer className={styles.cardFooter}>
                          <span className={styles.kindLine}>
                            {kindIcon(kind.category)}
                            <span>{kind.text}</span>
                          </span>
                          <span className={styles.footerMeta}>
                            {typeof listing.stars === 'number' ? (
                              <Tooltip
                                title={t('plugins.market.starsCount', {
                                  // This key is plain interpolation; i18next types reserve
                                  // `count` for plural numbers.
                                  count: listing.stars.toLocaleString() as unknown as number,
                                })}
                              >
                                <span className={styles.metric}>
                                  <Star size={12} aria-hidden="true" />
                                  <span>{formatCompactCount(listing.stars)}</span>
                                </span>
                              </Tooltip>
                            ) : typeof listing.weeklyDownloads === 'number'
                              && listing.weeklyDownloads > 0 ? (
                              <Tooltip
                                title={t('plugins.market.weeklyDownloads', {
                                  value: listing.weeklyDownloads.toLocaleString(),
                                })}
                              >
                                <span className={styles.metric}>
                                  <Download size={12} aria-hidden="true" />
                                  <span>{formatCompactCount(listing.weeklyDownloads)}</span>
                                </span>
                              </Tooltip>
                            ) : null}
                            {listing.latestVersion ? (
                              <span className={styles.version}>v{listing.latestVersion}</span>
                            ) : null}
                          </span>
                        </footer>
                      </article>
                    );
                  })}
                </div>
                {hasMoreListings ? (
                  <div className={styles.loadMoreBar}>
                    <span className={styles.showingCount}>
                      {t('plugins.market.showingCount', {
                        shown: Math.min(visibleCount, filteredListings.length),
                        total: filteredListings.length,
                      })}
                    </span>
                    <button
                      type="button"
                      className={styles.actionButton}
                      onClick={() => setVisibleCount((count) => count + MARKET_PAGE_SIZE)}
                    >
                      {t('plugins.market.loadMore')}
                    </button>
                  </div>
                ) : null}
              </>
            )}
          </div>
        </Spin>
      )}

      <MarketRegistryModal
        open={registryOpen}
        markets={markets}
        onClose={() => setRegistryOpen(false)}
        onChanged={handleMarketChanged}
      />
      <PluginMarketDetailModal
        open={Boolean(detailListing)}
        listing={detailListing}
        marketName={detailListing ? marketNameFor(detailListing) : ''}
        installing={
          detailListing
            ? installingPackage === getMarketListingKey(detailListing)
            : false
        }
        onInstall={() => {
          if (detailListing) {
            void handleInstall(detailListing);
          }
        }}
        onClose={() => setDetailPackage(null)}
      />
    </div>
  );
};

export default PluginMarketView;
