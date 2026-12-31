import React from 'react';
import type { TFunction } from 'i18next';
import { Modal } from '@/ui';
import { openExternalUrl } from '@/services';
import type { ProviderExternalLink } from './pluginFormatters';

/**
 * Ask the user to confirm the destination host before leaving AI Toolbox for
 * a third-party page (mirrors Magpie's `openKeysPage`). The content is built
 * from plain text nodes, so a plugin-provided URL cannot inject markup.
 */
export const confirmOpenExternalLink = (
  link: ProviderExternalLink,
  t: TFunction,
): void => {
  Modal.confirm({
    title: t('plugins.externalLink.title'),
    centered: true,
    okText: t('plugins.externalLink.open'),
    cancelText: t('common.cancel'),
    content: React.createElement(
      'div',
      {
        style: {
          display: 'flex',
          minWidth: 0,
          flexDirection: 'column',
          gap: 6,
          color: 'var(--color-text-secondary)',
          fontSize: 12,
          lineHeight: 1.5,
        },
      },
      React.createElement('div', null, t('plugins.externalLink.leaveNotice')),
      React.createElement(
        'div',
        {
          style: {
            color: 'var(--color-text-primary)',
            fontSize: 13,
            fontWeight: 600,
            wordBreak: 'break-all',
          },
        },
        link.hostname,
      ),
      React.createElement(
        'code',
        {
          style: {
            display: 'block',
            padding: '4px 6px',
            border: '1px solid var(--color-border)',
            borderRadius: 6,
            background: 'var(--color-bg-elevated)',
            color: 'var(--color-text-secondary)',
            fontSize: 11,
            lineHeight: 1.5,
            wordBreak: 'break-all',
          },
        },
        link.href,
      ),
    ),
    onOk: () => openExternalUrl(link.href),
  });
};
