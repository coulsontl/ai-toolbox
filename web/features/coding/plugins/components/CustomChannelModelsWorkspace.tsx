import React from 'react';
import { App } from 'antd';
import { useTranslation } from 'react-i18next';
import {
  fetchCustomChannelModels,
  type CustomChannelFetchedModel,
  type CustomChannelModel,
  type CustomChannelProtocol,
} from '@/services';
import {
  mergeCustomChannelModels,
  normalizeCustomChannelModel,
  type CustomChannelAutoSyncPatch,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import ChannelFetchedModelsPanel from './ChannelFetchedModelsPanel';
import ChannelModelsEditor from './ChannelModelsEditor';
import styles from './CustomChannelModals.module.less';

interface CustomChannelModelsWorkspaceProps {
  /** Whether the hosting dialog is open; closing resets the fetch drawer. */
  open: boolean;
  drawerOpen: boolean;
  onDrawerOpenChange: (open: boolean) => void;
  channelId?: string;
  protocol: CustomChannelProtocol;
  baseUrl: string;
  /** Typed key; empty means “use the stored key” on edit. */
  apiKey: string;
  models: CustomChannelModel[];
  onChange: (models: CustomChannelModel[]) => void;
  autoSyncModels?: boolean;
  autoSyncModelPattern?: string;
  onAutoSyncChange?: (patch: CustomChannelAutoSyncPatch) => void;
  /** `inline` embeds the model row in the channel form; `detailed` shows aliases. */
  mode?: 'inline' | 'detailed';
  /** Left-column content above the model editor (the channel form). */
  children?: React.ReactNode;
  /** Left-column content below the model editor (e.g. the remark field). */
  childrenAfter?: React.ReactNode;
}

/**
 * Shared model area of the channel editor and the model manager.
 *
 * Owns the fetched-model drawer, so “fetch upstream” always opens the right
 * panel and runs one fetch, while the dialogs only supply their own left-hand
 * form and a width driven by {@link CustomChannelModelsWorkspaceProps.drawerOpen}.
 */
const CustomChannelModelsWorkspace: React.FC<CustomChannelModelsWorkspaceProps> = ({
  open,
  drawerOpen,
  onDrawerOpenChange,
  channelId,
  protocol,
  baseUrl,
  apiKey,
  models,
  onChange,
  autoSyncModels,
  autoSyncModelPattern,
  onAutoSyncChange,
  mode = 'inline',
  children,
  childrenAfter,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [fetching, setFetching] = React.useState(false);
  const [fetchError, setFetchError] = React.useState<string | null>(null);
  const [fetchedModels, setFetchedModels] = React.useState<CustomChannelFetchedModel[]>([]);
  const [fetchSelection, setFetchSelection] = React.useState<Set<string>>(() => new Set());
  const [fetchSearch, setFetchSearch] = React.useState('');
  const [fetchOnlyMissing, setFetchOnlyMissing] = React.useState(true);
  const [hasFetched, setHasFetched] = React.useState(false);
  const fetchSeqRef = React.useRef(0);

  React.useEffect(() => {
    fetchSeqRef.current += 1;
    setFetching(false);
    setFetchError(null);
    setFetchedModels([]);
    setFetchSelection(new Set());
    setFetchSearch('');
    setFetchOnlyMissing(true);
    setHasFetched(false);
  }, [channelId, open]);

  const existingIds = React.useMemo(
    () => new Set(models.map((model) => model.id)),
    [models],
  );

  const canUseUpstream = Boolean(baseUrl.trim()) && Boolean(channelId || apiKey.trim());

  const handleFetch = async () => {
    if (!canUseUpstream) {
      return;
    }
    fetchSeqRef.current += 1;
    const seq = fetchSeqRef.current;
    setFetching(true);
    setFetchError(null);
    try {
      const response = await fetchCustomChannelModels({
        id: channelId,
        baseUrl: baseUrl.trim() || undefined,
        protocol,
        apiKey: apiKey.trim() || undefined,
      });
      if (seq !== fetchSeqRef.current) {
        return;
      }
      setFetchedModels(response.models);
      setFetchSelection(new Set());
      setHasFetched(true);
      if (response.models.length === 0) {
        message.info(t('plugins.accounts.custom.modelsEditor.fetchEmpty'));
      }
    } catch (error) {
      if (seq !== fetchSeqRef.current) {
        return;
      }
      setFetchError(formatPluginError(error));
    } finally {
      if (seq === fetchSeqRef.current) {
        setFetching(false);
      }
    }
  };

  const handleRequestFetch = () => {
    if (drawerOpen) {
      onDrawerOpenChange(false);
      return;
    }
    onDrawerOpenChange(true);
    void handleFetch();
  };

  const handleToggleFetchSelection = (modelId: string, checked: boolean) => {
    setFetchSelection((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(modelId);
      } else {
        next.delete(modelId);
      }
      return next;
    });
  };

  const handleSelectAllVisible = (modelIds: string[]) => {
    setFetchSelection((current) => {
      const next = new Set(current);
      for (const modelId of modelIds) {
        next.add(modelId);
      }
      return next;
    });
  };

  const handleAddSelected = () => {
    const additions = fetchedModels
      .filter((model) => fetchSelection.has(model.id))
      .map((model) => normalizeCustomChannelModel({
        id: model.id,
        name: model.name?.trim() || model.id,
        apiId: model.id,
      }));
    if (additions.length === 0) {
      return;
    }
    const nextModels = mergeCustomChannelModels(models, additions);
    const addedCount = nextModels.length - models.length;
    onChange(nextModels);
    setFetchSelection(new Set());
    message.success(t('plugins.accounts.custom.modelsEditor.fetchAdded', {
      count: addedCount,
    }));
  };

  return (
    <div className={drawerOpen ? styles.splitLayoutExpanded : styles.splitLayout}>
      <div className={styles.splitMain}>
        {children}
        <ChannelModelsEditor
          mode={mode}
          channelId={channelId}
          protocol={protocol}
          baseUrl={baseUrl}
          apiKey={apiKey}
          models={models}
          onChange={onChange}
          autoSyncModels={autoSyncModels}
          autoSyncModelPattern={autoSyncModelPattern}
          onAutoSyncChange={onAutoSyncChange}
          fetchDrawerOpen={drawerOpen}
          onRequestFetch={handleRequestFetch}
        />
        {childrenAfter}
      </div>

      {drawerOpen ? (
        <ChannelFetchedModelsPanel
          models={fetchedModels}
          existingIds={existingIds}
          selection={fetchSelection}
          search={fetchSearch}
          onlyMissing={fetchOnlyMissing}
          loading={fetching}
          error={fetchError}
          hasFetched={hasFetched}
          onSearchChange={setFetchSearch}
          onOnlyMissingChange={setFetchOnlyMissing}
          onToggle={handleToggleFetchSelection}
          onSelectAll={handleSelectAllVisible}
          onClearSelection={() => setFetchSelection(new Set())}
          onAddSelected={handleAddSelected}
          onRefresh={() => void handleFetch()}
          onCollapse={() => onDrawerOpenChange(false)}
        />
      ) : null}
    </div>
  );
};

export default CustomChannelModelsWorkspace;
