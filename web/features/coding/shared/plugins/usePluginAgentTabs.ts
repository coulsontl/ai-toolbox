import React from 'react';
import { listen } from '@tauri-apps/api/event';
import { listPluginCliTargets } from '@/services';
import { PLUGIN_AGENT_TAB_PREFIX } from '@/utils/codingTabOrder';

export interface PluginAgentTabDescriptor {
  key: string;
  label: string;
  iconKey?: string;
  path: string;
}

const AGENT_TAB_REFRESH_EVENTS = ['config-changed', 'plugins-updated', 'plugins-changed'] as const;

/**
 * Subscribe to active plugin CLI agent tabs (`mode === 'agent_cli' && supported`).
 * Shared by MainLayout (top tab bar) and GeneralSettingsPage (Module Visibility)
 * so both surfaces always render the same live set of plugin-provided tabs.
 */
export const usePluginAgentTabs = (): PluginAgentTabDescriptor[] => {
  const [agentTabs, setAgentTabs] = React.useState<PluginAgentTabDescriptor[]>([]);

  React.useEffect(() => {
    let disposed = false;
    let requestSeq = 0;

    const loadAgentTabs = async () => {
      const seq = ++requestSeq;
      try {
        const targets = await listPluginCliTargets();
        if (disposed || seq !== requestSeq) {
          return;
        }
        setAgentTabs(
          targets
            .filter((target) => target.mode === 'agent_cli' && target.supported)
            .map((target) => ({
              key: target.cliKey,
              label: target.label,
              iconKey: target.icon ?? undefined,
              path: `/coding/agent/${encodeURIComponent(
                target.cliKey.startsWith(PLUGIN_AGENT_TAB_PREFIX)
                  ? target.cliKey.slice(PLUGIN_AGENT_TAB_PREFIX.length)
                  : target.cliKey,
              )}`,
            })),
        );
      } catch {
        // Keep static tabs working when the plugin backend is unavailable;
        // subsequent events will retry automatically.
      }
    };

    void loadAgentTabs();

    const unlisteners: Array<() => void> = [];
    void (async () => {
      for (const eventName of AGENT_TAB_REFRESH_EVENTS) {
        const dispose = await listen(eventName, () => {
          void loadAgentTabs();
        });
        if (disposed) {
          dispose();
          return;
        }
        unlisteners.push(dispose);
      }
    })();

    return () => {
      disposed = true;
      unlisteners.forEach((dispose) => dispose());
    };
  }, []);

  return agentTabs;
};
