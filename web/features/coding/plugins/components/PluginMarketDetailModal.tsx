import React from 'react';
import { App, Modal, Tooltip } from '@/ui';
import { Check, Copy, Download, ExternalLink, Loader2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { openExternalUrl } from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import type { MarketPluginListing } from '@/services';
import {
  formatRelativeTime,
  getPluginKindCategory,
  getPluginSummary,
} from '../utils/pluginFormatters';
import {
  resolveMarketExternalLink,
  resolveMarketInstallCommand,
} from '../utils/marketHelpers';
import PluginIcon from './PluginIcon';
import styles from './PluginMarketDetailModal.module.less';

interface PluginMarketDetailModalProps {
  open: boolean;
  listing: MarketPluginListing | null;
  marketName: string;
  installing: boolean;
  onInstall: () => void;
  onClose: () => void;
}

const PluginMarketDetailModal: React.FC<PluginMarketDetailModalProps> = ({
  open,
  listing,
  marketName,
  installing,
  onInstall,
  onClose,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();

  if (!listing) {
    return null;
  }

  const category = getPluginKindCategory(listing.kind);
  const kindLabel = category === 'middleware'
    ? t('plugins.kind.middleware')
    : category === 'both'
      ? t('plugins.kind.both')
      : category === 'page'
        ? t('plugins.kind.page')
        : category === 'agent'
          ? t('plugins.kind.agent')
          : category === 'extension'
            ? t('plugins.kind.extension')
            : category === 'unknown'
              ? t('plugins.kind.unknown')
              : t('plugins.kind.provider');
  const sourceLabel = marketName
    || (listing.community ? t('plugins.market.communitySource') : t('plugins.market.detail.unknownSource'));
  const summary = getPluginSummary(listing.summary, i18n.language)
    || listing.description
    || listing.package;
  const description = listing.description || summary;
  const showDescription = Boolean(description && description.trim() !== summary.trim());
  const installedLabel = listing.installedVersion
    ? t('plugins.market.installedVersion', { version: listing.installedVersion })
    : t('plugins.market.installed');
  const externalLink = resolveMarketExternalLink(listing);
  const installCommand = resolveMarketInstallCommand(listing);
  const updatedLabel = listing.pushedAt
    ? formatRelativeTime(listing.pushedAt, i18n.language)
    : '';

  const handleCopyInstallCommand = async () => {
    if (!installCommand) return;
    try {
      await copyTextToClipboard(installCommand);
      message.success(t('common.copied'));
    } catch {
      message.error(t('common.copyFailed'));
    }
  };

  return (
    <Modal
      open={open}
      width={560}
      footer={null}
      closable={false}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
      aria-label={t('plugins.market.detail.title')}
    >
      <div className={styles.content}>
        <header className={styles.header}>
          <span className={styles.headerIcon}>
            <PluginIcon icon={listing.icon} name={listing.name || listing.package} size={44} />
          </span>
          <div className={styles.headerText}>
            <h3 className={styles.title}>{listing.name || listing.package}</h3>
            <div className={styles.subtitle}>
              <span>{sourceLabel}</span>
              {listing.package ? (
                <>
                  <span aria-hidden="true">·</span>
                  <span className={styles.packageName} title={listing.package}>
                    {listing.package}
                  </span>
                </>
              ) : null}
            </div>
          </div>
          <div className={styles.headerAction}>
            {listing.installed ? (
              <span className={styles.installedLabel}>
                <Check size={13} aria-hidden="true" />
                {installedLabel}
              </span>
            ) : (
              <button
                type="button"
                className={styles.installPill}
                disabled={installing}
                onClick={onInstall}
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
            )}
          </div>
        </header>

        <p className={styles.summary}>{summary}</p>

        <div className={styles.attributes}>
          <div className={styles.attribute}>
            <span className={styles.attributeLabel}>
              {t('plugins.market.detail.version')}
            </span>
            <span className={styles.attributeValue}>
              {listing.latestVersion ? `v${listing.latestVersion}` : '—'}
            </span>
          </div>
          <div className={styles.attribute}>
            <span className={styles.attributeLabel}>
              {t('plugins.market.detail.type')}
            </span>
            <span className={styles.attributeValue}>{kindLabel}</span>
          </div>
          <div className={styles.attribute}>
            <span className={styles.attributeLabel}>
              {t('plugins.market.detail.source')}
            </span>
            <span className={styles.attributeValue} title={sourceLabel}>
              {sourceLabel}
            </span>
          </div>
          <div className={styles.attribute}>
            <span className={styles.attributeLabel}>
              {t('plugins.market.detail.provides')}
            </span>
            <span className={styles.attributeValue}>
              {listing.providers.length > 0
                ? t('plugins.market.detail.channelCount', {
                  count: listing.providers.length,
                })
                : category === 'page'
                  ? t('plugins.market.detail.pagePlugin')
                  : '—'}
            </span>
          </div>
          {typeof listing.stars === 'number' ? (
            <div className={styles.attribute}>
              <span className={styles.attributeLabel}>
                {t('plugins.market.detail.stars')}
              </span>
              <span className={styles.attributeValue}>
                {listing.stars.toLocaleString()}
              </span>
            </div>
          ) : null}
          {typeof listing.weeklyDownloads === 'number' && listing.weeklyDownloads > 0 ? (
            <div className={styles.attribute}>
              <span className={styles.attributeLabel}>
                {t('plugins.market.detail.weeklyDownloads')}
              </span>
              <span className={styles.attributeValue}>
                {listing.weeklyDownloads.toLocaleString()}
              </span>
            </div>
          ) : null}
          {updatedLabel ? (
            <div className={styles.attribute}>
              <span className={styles.attributeLabel}>
                {t('plugins.market.detail.updated')}
              </span>
              <span className={styles.attributeValue} title={listing.pushedAt ?? undefined}>
                {updatedLabel}
              </span>
            </div>
          ) : null}
        </div>

        {externalLink ? (
          <button
            type="button"
            className={styles.npmLink}
            onClick={() => void openExternalUrl(externalLink.url)}
          >
            <ExternalLink size={13} aria-hidden="true" />
            <span>
              {externalLink.kind === 'github'
                ? t('plugins.market.detail.githubLink')
                : t('plugins.market.detail.npmLink')}
            </span>
          </button>
        ) : null}

        {showDescription || listing.providers.length > 0 || installCommand ? (
          <section className={styles.section}>
            {showDescription ? (
              <>
                <h4 className={styles.sectionTitle}>
                  {t('plugins.market.detail.descriptionTitle')}
                </h4>
                <p className={styles.description}>{description}</p>
              </>
            ) : null}
            {listing.providers.length > 0 ? (
              <div className={styles.providers}>
                <span className={styles.providersLabel}>
                  {t('plugins.market.detail.providersTitle')}
                </span>
                <div className={styles.providerList}>
                  {listing.providers.map((provider) => (
                    <span key={provider} className={styles.providerTag}>
                      {provider}
                    </span>
                  ))}
                </div>
              </div>
            ) : null}
            {installCommand ? (
              <div className={styles.installCommand}>
                <span className={styles.installCommandLabel}>
                  {t('plugins.market.detail.installCommand')}
                </span>
                <div className={styles.installCommandRow}>
                  <code className={styles.installCommandCode} title={installCommand}>
                    {installCommand}
                  </code>
                  <Tooltip title={t('common.copy')}>
                    <button
                      type="button"
                      className={styles.installCommandCopy}
                      aria-label={t('common.copy')}
                      onClick={() => void handleCopyInstallCommand()}
                    >
                      <Copy size={14} aria-hidden="true" />
                    </button>
                  </Tooltip>
                </div>
              </div>
            ) : null}
          </section>
        ) : null}

        <footer className={styles.footer}>
          <span className={styles.safety}>
            {listing.unverified
              ? t('plugins.market.detail.unverifiedSafety')
              : t('plugins.market.detail.safety')}
          </span>
          <button type="button" className={styles.closeButton} onClick={onClose}>
            {t('plugins.market.detail.close')}
          </button>
        </footer>
      </div>
    </Modal>
  );
};

export default PluginMarketDetailModal;
