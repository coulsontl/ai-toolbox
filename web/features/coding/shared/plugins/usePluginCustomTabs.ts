import React from 'react';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { listPluginTabs, type RegisteredPluginTab } from '@/services';
import type { SubTab } from '@/constants';
import PluginPageGlyph from '@/features/coding/plugins/components/PluginPageGlyph';
import { getPluginTabTitle } from '@/features/coding/plugins/utils/pluginFormatters';
import { getPluginsWorkbenchPath } from '@/features/coding/plugins/utils/pluginNavigation';
import { PLUGIN_CUSTOM_TAB_PREFIX } from '@/utils/codingTabOrder';

export { isPluginCustomTabKey } from '@/utils/codingTabOrder';

/** Stable top-bar key of one plugin tab. */
export const getPluginCustomTabKey = (
  tab: Pick<RegisteredPluginTab, 'pluginId' | 'tabId'>,
): string => `${PLUGIN_CUSTOM_TAB_PREFIX}${tab.pluginId}:${tab.tabId}`;

interface PluginCustomTabsState {
  tabs: RegisteredPluginTab[];
  subTabs: SubTab[];
  /** True after the first lookup settled, even when the command is missing. */
  ready: boolean;
}

/**
 * Every enabled plugin tab, projected onto the coding top bar. A missing
 * backend command degrades to an empty list: static tabs must keep working.
 */
export const usePluginCustomTabs = (): PluginCustomTabsState => {
  const { i18n } = useTranslation();
  const [tabs, setTabs] = React.useState<RegisteredPluginTab[]>([]);
  const [ready, setReady] = React.useState(false);

  React.useEffect(() => {
    let disposed = false;
    let requestSeq = 0;
    const load = async () => {
      const requestId = requestSeq + 1;
      requestSeq = requestId;
      try {
        const nextTabs = await listPluginTabs();
        if (disposed || requestId !== requestSeq) {
          return;
        }
        setTabs(nextTabs);
      } catch {
        // An older backend has no `plugins_list_tabs`; keep whatever was last
        // known instead of tearing down the top bar.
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
    for (const eventName of ['plugins-changed', 'plugins-updated', 'config-changed']) {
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

  const subTabs = React.useMemo<SubTab[]>(() => tabs.map((tab) => {
    const title = getPluginTabTitle(tab, i18n.language);
    return {
      key: getPluginCustomTabKey(tab),
      labelKey: 'plugins.navLabel',
      label: title,
      icon: React.createElement(PluginPageGlyph, {
        iconDataUrl: tab.iconDataUrl,
        pluginIcon: tab.pluginIcon,
        pluginName: tab.pluginName || tab.packageName,
        title,
        size: 16,
      }),
      path: getPluginsWorkbenchPath(tab.pluginId, tab.tabId),
    };
  }), [i18n.language, tabs]);

  return { tabs, subTabs, ready };
};
