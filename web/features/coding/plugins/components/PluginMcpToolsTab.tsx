import React from 'react';
import { App, Spin, Tooltip } from '@/ui';
import {
  Copy,
  Loader2,
  RefreshCw,
  Wrench,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  ResizableGridHeaderCell,
  useResizableColumns,
} from '@/components/common/TableColumnResize';
import {
  listPluginTools,
  syncPluginToolsMcpServer,
  type InstalledPluginRecord,
  type PluginToolDto,
  type PluginToolsSummaryDto,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { applyPublicUrl } from '@/utils/publicUrl';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  MCP_TOOLS_TABLE_COLUMN_SPECS,
  buildMcpToolsTableGridLayout,
  type McpToolsTableColumnKey,
} from '../utils/searchToolsHelpers';
import styles from './PluginToolsCenterView.module.less';

interface PluginMcpToolsTabProps {
  active: boolean;
  refreshKey: number;
  installedPlugins: InstalledPluginRecord[];
}

const SKILLS_READ_PERMISSION = 'skills:read';
const MCP_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-tools-mcp:column-widths';

const PluginMcpToolsTab: React.FC<PluginMcpToolsTabProps> = ({
  active,
  refreshKey,
  installedPlugins,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);

  const [summary, setSummary] = React.useState<PluginToolsSummaryDto | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [syncing, setSyncing] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const {
    columnWidths: mcpColumnWidths,
    resizingKey: resizingMcpColumn,
    startResize: startMcpResize,
    resetColumnWidth: resetMcpColumnWidth,
  } = useResizableColumns<McpToolsTableColumnKey>({
    storageKey: MCP_COLUMN_WIDTHS_STORAGE_KEY,
    specs: MCP_TOOLS_TABLE_COLUMN_SPECS,
  });
  const mcpTableGridLayout = React.useMemo(
    () => buildMcpToolsTableGridLayout(mcpColumnWidths),
    [mcpColumnWidths],
  );
  const mcpTableGridStyle: React.CSSProperties = {
    gridTemplateColumns: mcpTableGridLayout.gridTemplateColumns,
    minWidth: mcpTableGridLayout.minWidth,
  };

  const load = React.useCallback(async (manual: boolean) => {
    if (manual) {
      setRefreshing(true);
    }
    try {
      const next = await listPluginTools();
      setSummary(next);
      setError(null);
    } catch (loadError) {
      setError(t('plugins.tools.mcp.loadFailed', { error: formatPluginError(loadError) }));
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  }, [t]);

  React.useEffect(() => {
    void load(false);
  }, [load, refreshKey]);

  // Re-read when the tab becomes visible again; the parent also bumps
  // refreshKey on plugins-changed/plugins-updated.
  const wasActiveRef = React.useRef(active);
  React.useEffect(() => {
    if (active && !wasActiveRef.current) {
      void load(false);
    }
    wasActiveRef.current = active;
  }, [active, load]);

  const pluginRecordsByKey = React.useMemo(() => {
    const map = new Map<string, InstalledPluginRecord>();
    for (const plugin of installedPlugins) {
      if (plugin.id) map.set(plugin.id, plugin);
      if (plugin.spec) map.set(plugin.spec, plugin);
    }
    return map;
  }, [installedPlugins]);

  const resolvedEndpoint = applyPublicUrl(summary?.endpointUrl ?? '', publicUrl);
  const tools = summary?.tools ?? [];

  const handleCopyEndpoint = async () => {
    if (!summary?.endpointUrl) return;
    try {
      await copyTextToClipboard(applyPublicUrl(
        summary.endpointUrl,
        useRuntimeStore.getState().capabilities.publicUrl,
      ));
      message.success(t('plugins.tools.mcp.copySuccess'));
    } catch (copyError) {
      message.error(
        t('plugins.tools.mcp.copyFailed', { error: formatPluginError(copyError) }),
      );
    }
  };

  const handleSync = async () => {
    if (syncing) return;
    setSyncing(true);
    try {
      await syncPluginToolsMcpServer();
      message.success(t('plugins.tools.mcp.syncSuccess'));
      await load(false);
    } catch (syncError) {
      message.error(
        t('plugins.tools.mcp.syncFailed', { error: formatPluginError(syncError) }),
      );
    } finally {
      setSyncing(false);
    }
  };

  const handleRefresh = async () => {
    await load(true);
  };

  const recordForTool = (tool: PluginToolDto): InstalledPluginRecord | undefined =>
    pluginRecordsByKey.get(tool.pluginId) ?? pluginRecordsByKey.get(tool.pluginSpec);

  const toolReadsSkills = (tool: PluginToolDto): boolean => {
    if (tool.readsSkills === true) return true;
    const record = recordForTool(tool);
    return Boolean(record?.permissions?.includes(SKILLS_READ_PERMISSION));
  };

  return (
    <div className={styles.tabRoot}>
      <div className={styles.statusBar}>
        <div className={styles.statusMain}>
          <span
            className={`${styles.statusDot} ${
              summary?.gatewayRunning ? styles.statusDotOk : styles.statusDotOff
            }`}
            aria-hidden="true"
          />
          <span className={styles.statusLabel}>
            {summary?.gatewayRunning
              ? t('plugins.tools.mcp.gatewayRunning')
              : t('plugins.tools.mcp.gatewayStopped')}
          </span>
          {summary?.mcpServerId ? (
            <span className={styles.syncedTag}>{t('plugins.tools.mcp.synced')}</span>
          ) : null}
          {resolvedEndpoint ? (
            <span className={styles.endpointGroup}>
              <code className={styles.endpointCode} title={resolvedEndpoint}>
                {resolvedEndpoint}
              </code>
              <Tooltip title={t('plugins.tools.mcp.copyEndpoint')}>
                <button
                  type="button"
                  className={styles.iconButton}
                  aria-label={t('plugins.tools.mcp.copyEndpoint')}
                  onClick={() => void handleCopyEndpoint()}
                >
                  <Copy size={14} aria-hidden="true" />
                </button>
              </Tooltip>
            </span>
          ) : null}
          <span className={styles.statusCount}>
            {t('plugins.tools.mcp.toolCount', { count: tools.length })}
          </span>
        </div>
        <div className={styles.statusActions}>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={syncing || loading}
            onClick={() => void handleSync()}
          >
            {syncing ? (
              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            ) : (
              <Wrench size={14} aria-hidden="true" />
            )}
            <span>
              {syncing ? t('plugins.tools.mcp.syncing') : t('plugins.tools.mcp.sync')}
            </span>
          </button>
          <Tooltip title={t('common.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('common.refresh')}
              disabled={refreshing}
              onClick={() => void handleRefresh()}
            >
              <RefreshCw
                size={15}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
            </button>
          </Tooltip>
        </div>
      </div>

      {error ? <InlineNotice type="error" title={error} /> : null}

      {loading && !summary ? (
        <div className={styles.loadingState}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : null}

      {!loading && tools.length === 0 ? (
        <div className={styles.emptyState}>
          <span className={styles.emptyIcon}>
            <Wrench size={18} aria-hidden="true" />
          </span>
          <div className={styles.emptyTitle}>{t('plugins.tools.mcp.emptyTitle')}</div>
          <p className={styles.emptyDesc}>{t('plugins.tools.mcp.emptyDesc')}</p>
        </div>
      ) : null}

      {tools.length > 0 ? (
        <div className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.tools.mcp.listTitle')}</h3>
            <span className={styles.sectionHint}>
              {t('plugins.tools.mcp.toolCount', { count: tools.length })}
            </span>
          </div>
          <div className={styles.tableScroll}>
            <div className={`${styles.tableGrid} ${styles.tableHeader}`} style={mcpTableGridStyle}>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startMcpResize('tool', event)}
                onReset={() => resetMcpColumnWidth('tool')}
                active={resizingMcpColumn === 'tool'}
                gap={10}
              >
                {t('plugins.tools.mcp.columnTool')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startMcpResize('plugin', event)}
                onReset={() => resetMcpColumnWidth('plugin')}
                active={resizingMcpColumn === 'plugin'}
                gap={10}
              >
                {t('plugins.tools.mcp.columnPlugin')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startMcpResize('description', event)}
                onReset={() => resetMcpColumnWidth('description')}
                active={resizingMcpColumn === 'description'}
                gap={10}
              >
                {t('plugins.tools.mcp.columnDescription')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startMcpResize('tags', event)}
                onReset={() => resetMcpColumnWidth('tags')}
                active={resizingMcpColumn === 'tags'}
                placement="edge"
              >
                {t('plugins.tools.mcp.columnTags')}
              </ResizableGridHeaderCell>
            </div>
            {tools.map((tool) => {
              const record = recordForTool(tool);
              const pluginName = tool.pluginName || record?.displayName || tool.pluginSpec;
              const readsSkills = toolReadsSkills(tool);
              return (
                <div
                  key={`${tool.pluginId}:${tool.mcpName}`}
                  className={`${styles.tableGrid} ${styles.tableRow}`}
                  style={mcpTableGridStyle}
                >
                  <div className={styles.cellMain}>
                    <span className={styles.mcpToolName}>{tool.mcpName}</span>
                    <span className={styles.cellSub} title={tool.toolName}>
                      {tool.toolName}
                    </span>
                  </div>
                  <div className={styles.cellMain}>
                    <span className={styles.cellTitle} title={pluginName}>
                      {pluginName}
                    </span>
                    <span className={styles.cellSub} title={tool.pluginSpec}>
                      {tool.pluginSpec}
                    </span>
                  </div>
                  <div className={styles.mcpDescription}>
                    {tool.description || '—'}
                  </div>
                  <div className={styles.tagList}>
                    {readsSkills ? (
                      <Tooltip title={t('plugins.tools.mcp.skillsReadTooltip')}>
                        <span
                          className={`${styles.tagChip} ${styles.tagChipAccent} ${styles.mcpSkillsBadge}`}
                        >
                          {t('plugins.tools.mcp.skillsRead')}
                        </span>
                      </Tooltip>
                    ) : (
                      <span className={styles.mutedText}>—</span>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      ) : null}
    </div>
  );
};

export default PluginMcpToolsTab;
