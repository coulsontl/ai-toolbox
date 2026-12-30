import React from 'react';
import { Globe, Wrench, type LucideIcon } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import type { InstalledPluginRecord } from '@/services';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import { KeepAliveScope } from '@/components/layout/KeepAliveOutlet';
import {
  getPluginsToolTabPath,
  type PluginToolTabKey,
} from '../utils/pluginNavigation';
import PluginMcpToolsTab from './PluginMcpToolsTab';
import PluginSearchToolsTab from './PluginSearchToolsTab';
import styles from './PluginToolsCenterView.module.less';

/**
 * Declarative registry of Tools Center tabs. Future tools (image
 * recognition, image generation, speech, documents…) plug in here with one
 * entry plus one panel component; the tab bar and URL routing stay untouched.
 */
export interface PluginToolTabDefinition {
  key: PluginToolTabKey;
  labelKey: string;
  icon: LucideIcon;
}

export const PLUGIN_TOOL_TABS: readonly PluginToolTabDefinition[] = [
  {
    key: 'search',
    labelKey: 'plugins.tools.tabs.search',
    icon: Globe,
  },
  {
    key: 'mcp',
    labelKey: 'plugins.tools.tabs.mcp',
    icon: Wrench,
  },
];

interface PluginToolsCenterViewProps {
  /** The Tools Center stage is the active, visible management tab. */
  active: boolean;
  /** Sub-tab resolved from `/plugins/tools/:toolTab` (defaults to search). */
  toolTab: PluginToolTabKey;
  /** Parent refresh counter; a change re-reads the active tab data. */
  refreshKey: number;
  /** Installed plugin records used for plugin options and permission flags. */
  installedPlugins: InstalledPluginRecord[];
  /** Open the shared plugin options modal for a plugin. */
  onEditOptions: (pluginId: string) => void;
  /** Reloads installed records and registered pages after an inline install. */
  onPluginsChanged?: () => Promise<void> | void;
}

const PluginToolsCenterView: React.FC<PluginToolsCenterViewProps> = ({
  active,
  toolTab,
  refreshKey,
  installedPlugins,
  onEditOptions,
  onPluginsChanged,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [visitedTabs, setVisitedTabs] = React.useState<Set<PluginToolTabKey>>(
    () => new Set([toolTab]),
  );

  React.useEffect(() => {
    setVisitedTabs((current) => {
      if (current.has(toolTab)) {
        return current;
      }
      const next = new Set(current);
      next.add(toolTab);
      return next;
    });
  }, [toolTab]);

  // Literal t() calls per registry entry: the i18n scanner only sees static keys.
  const labelForTab = (key: PluginToolTabKey): string => {
    if (key === 'search') return t('plugins.tools.tabs.search');
    return t('plugins.tools.tabs.mcp');
  };

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.tools.title')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.tools.subtitle')}</p>
        </div>
      </div>

      <SegmentedTabs<PluginToolTabKey>
        value={toolTab}
        role="tablist"
        ariaLabel={t('plugins.tools.title')}
        options={PLUGIN_TOOL_TABS.map((tab) => {
          const Icon = tab.icon;
          return {
            value: tab.key,
            icon: <Icon size={14} aria-hidden="true" />,
            label: labelForTab(tab.key),
          };
        })}
        onChange={(nextTab) => navigate(getPluginsToolTabPath(nextTab))}
      />

      <div className={styles.tabPanels}>
        {visitedTabs.has('search') ? (
          <div
            id="plugin-tools-panel-search"
            role="tabpanel"
            className={styles.tabPanel}
            style={{ display: toolTab === 'search' ? undefined : 'none' }}
          >
            <KeepAliveScope active={toolTab === 'search'}>
              <PluginSearchToolsTab
                active={active && toolTab === 'search'}
                refreshKey={refreshKey}
                installedPlugins={installedPlugins}
                onEditOptions={onEditOptions}
                onPluginsChanged={onPluginsChanged}
              />
            </KeepAliveScope>
          </div>
        ) : null}
        {visitedTabs.has('mcp') ? (
          <div
            id="plugin-tools-panel-mcp"
            role="tabpanel"
            className={styles.tabPanel}
            style={{ display: toolTab === 'mcp' ? undefined : 'none' }}
          >
            <KeepAliveScope active={toolTab === 'mcp'}>
              <PluginMcpToolsTab
                active={active && toolTab === 'mcp'}
                refreshKey={refreshKey}
                installedPlugins={installedPlugins}
              />
            </KeepAliveScope>
          </div>
        ) : null}
      </div>
    </div>
  );
};

export default PluginToolsCenterView;
