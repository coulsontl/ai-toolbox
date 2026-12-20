import React from 'react';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { listPluginPages, type RegisteredPluginPage } from '@/services';
import type { SubTab } from '@/constants';
import PluginPageGlyph from '@/features/coding/plugins/components/PluginPageGlyph';
import { getPluginPageTitle } from '@/features/coding/plugins/utils/pluginFormatters';
import { getPluginsStandalonePagePath } from '@/features/coding/plugins/utils/pluginNavigation';
import { buildPluginPageTabKey } from '@/utils/codingTabOrder';

export { isPluginPageTabKey } from '@/utils/codingTabOrder';

/** Stable top-bar key of one plugin page. */
export const getPluginPageTabKey = (
  page: Pick<RegisteredPluginPage, 'pluginId' | 'pageId'>,
): string => buildPluginPageTabKey(page.pluginId, page.pageId);

interface PluginPagesState {
  pages: RegisteredPluginPage[];
  subTabs: SubTab[];
  /** True after the first lookup settled, even when the command is missing. */
  ready: boolean;
}

/**
 * Every page registered by an installed, enabled plugin, projected onto the
 * plugin page/tab navigation. A missing backend command degrades to an empty
 * list: the rest of the workbench must keep working.
 */
export const usePluginPages = (): PluginPagesState => {
  const { i18n } = useTranslation();
  const [pages, setPages] = React.useState<RegisteredPluginPage[]>([]);
  const [ready, setReady] = React.useState(false);

  React.useEffect(() => {
    let disposed = false;
    let requestSeq = 0;
    const load = async () => {
      const requestId = requestSeq + 1;
      requestSeq = requestId;
      try {
        const nextPages = await listPluginPages();
        if (disposed || requestId !== requestSeq) {
          return;
        }
        setPages(nextPages);
      } catch {
        // An older backend has no `plugins_list_pages`; keep whatever was last
        // known instead of tearing down the tab bar.
      } finally {
        if (!disposed && requestId === requestSeq) {
          setReady(true);
        }
      }
    };

    void load();
    const stops: Array<() => void> = [];
    const subscribe = (eventName: string) => {
      void listen(eventName, () => {
        void load();
      }).then((stop) => {
        if (disposed) {
          stop();
          return;
        }
        stops.push(stop);
      }).catch(() => {
        // The event bridge is unavailable in a browser preview.
      });
    };
    for (const eventName of [
      'plugins-changed',
      'plugins-updated',
      'config-changed',
      'plugin-page-sort-changed',
    ]) {
      subscribe(eventName);
    }

    return () => {
      disposed = true;
      requestSeq += 1;
      for (const stop of stops) {
        stop();
      }
    };
  }, []);

  const subTabs = React.useMemo<SubTab[]>(() => pages.map((page) => {
    const title = getPluginPageTitle(page, i18n.language);
    return {
      key: getPluginPageTabKey(page),
      labelKey: 'plugins.navLabel',
      label: title,
      icon: React.createElement(PluginPageGlyph, {
        iconDataUrl: page.iconDataUrl,
        pluginIcon: page.pluginIcon,
        pluginName: page.pluginName || page.packageName,
        title,
        size: 16,
      }),
      path: getPluginsStandalonePagePath(page.pluginId, page.pageId),
    };
  }), [i18n.language, pages]);

  return { pages, subTabs, ready };
};
