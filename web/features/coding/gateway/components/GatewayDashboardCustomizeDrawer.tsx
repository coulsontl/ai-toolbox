import React from 'react';
import { Button, Drawer, Empty, Popconfirm, Switch, Tooltip } from 'antd';
import { GripVertical, Pencil, Plus, RotateCcw, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  DndContext,
  KeyboardSensor,
  PointerSensor,
  closestCenter,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis } from '@dnd-kit/modifiers';
import { CSS } from '@dnd-kit/utilities';
import {
  resetGatewayDashboardLayout,
  saveGatewayDashboardLayout,
  type GatewayDashboardLayout,
  type GatewayDashboardWidgetConfig,
  type GatewayDashboardWidgetSpan,
  type RegisteredPluginGatewayWidget,
  type RegisteredPluginPanel,
} from '@/services';
import InlineNotice from '@/components/common/InlineNotice';
import { ManagementSegmented } from '../../shared/management';
import { formatPluginError } from '../../plugins/utils/pluginFormatters';
import {
  cloneGatewayDashboardLayout,
  removeDashboardWidget,
  reorderDashboardWidgets,
  toggleDashboardWidgetHidden,
  updateDashboardWidget,
} from '../utils/gatewayDashboard';
import {
  getGatewayDashboardKindLabel,
  getGatewayDashboardSpanLabel,
  resolveGatewayWidgetDisplayTitle,
} from '../utils/gatewayDashboardLabels';
import styles from './GatewayDashboardCustomizeDrawer.module.less';

export interface GatewayDashboardCustomizeDrawerProps {
  open: boolean;
  layout: GatewayDashboardLayout;
  pluginWidgets: RegisteredPluginGatewayWidget[];
  pluginPanels: RegisteredPluginPanel[];
  onClose: () => void;
  onLayoutChange: (layout: GatewayDashboardLayout) => void;
  onAddWidget: () => void;
  onEditWidget: (widget: GatewayDashboardWidgetConfig) => void;
}

interface DrawerError {
  kind: 'save' | 'reset';
  detail: string;
}

interface SortableWidgetRowProps {
  widget: GatewayDashboardWidgetConfig;
  displayTitle: string;
  pluginMissing: boolean;
  busy: boolean;
  onSpanChange: (span: GatewayDashboardWidgetSpan) => void;
  onVisibilityChange: (checked: boolean) => void;
  onEdit: () => void;
  onDelete: () => void;
}

const SortableWidgetRow: React.FC<SortableWidgetRowProps> = ({
  widget,
  displayTitle,
  pluginMissing,
  busy,
  onSpanChange,
  onVisibilityChange,
  onEdit,
  onDelete,
}) => {
  const { t } = useTranslation();
  const {
    attributes,
    listeners,
    setNodeRef,
    setActivatorNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({
    id: widget.id,
    disabled: { draggable: busy, droppable: busy },
  });

  const span: GatewayDashboardWidgetSpan = widget.span === 'half' ? 'half' : 'full';
  const spanOptions = [
    { value: 'full' as const, label: getGatewayDashboardSpanLabel(t, 'full') },
    { value: 'half' as const, label: getGatewayDashboardSpanLabel(t, 'half') },
  ];
  const dragHandleLabel = t('gateway.page.statistics.dashboard.drawer.dragHandle');
  const editLabel = t('gateway.page.statistics.dashboard.drawer.editWidget');
  const deleteLabel = t('gateway.page.statistics.dashboard.drawer.deleteWidget');
  const visibleAriaLabel = t('gateway.page.statistics.dashboard.drawer.visibleAria');

  return (
    <article
      ref={setNodeRef}
      className={[
        styles.widgetRow,
        widget.hidden ? styles.widgetRowHidden : '',
        isDragging ? styles.widgetRowDragging : '',
      ].filter(Boolean).join(' ')}
      style={{
        transform: CSS.Transform.toString(transform),
        transition,
      }}
    >
      <div className={styles.rowHeader}>
        <button
          ref={setActivatorNodeRef}
          type="button"
          className={styles.dragHandle}
          aria-label={dragHandleLabel}
          disabled={busy}
          {...attributes}
          {...listeners}
        >
          <GripVertical size={14} aria-hidden="true" />
        </button>
        <div className={styles.rowMain}>
          <div className={styles.rowTitleLine}>
            <span className={styles.rowTitle} title={displayTitle}>{displayTitle}</span>
            {pluginMissing ? (
              <span className={styles.missingBadge}>
                {t('gateway.page.statistics.dashboard.drawer.pluginMissing')}
              </span>
            ) : null}
          </div>
          <div className={styles.rowMeta}>
            <span>{getGatewayDashboardKindLabel(t, widget.kind)}</span>
            <span className={styles.metaSeparator} aria-hidden="true">·</span>
            <span>{getGatewayDashboardSpanLabel(t, span)}</span>
          </div>
        </div>
        <div className={styles.rowActions}>
          <Tooltip title={editLabel}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={editLabel}
              disabled={busy}
              onClick={onEdit}
            >
              <Pencil size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={deleteLabel}>
            <button
              type="button"
              className={[styles.iconButton, styles.iconButtonDanger].join(' ')}
              aria-label={deleteLabel}
              disabled={busy}
              onClick={onDelete}
            >
              <Trash2 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>
      <div className={styles.rowControls}>
        <ManagementSegmented<GatewayDashboardWidgetSpan>
          className={styles.spanControl}
          value={span}
          options={spanOptions}
          onChange={onSpanChange}
          ariaLabel={t('gateway.page.statistics.dashboard.drawer.spanAria')}
          disabled={busy}
        />
        <Tooltip title={visibleAriaLabel}>
          <div className={styles.visibilityControl}>
            <Switch
              size="small"
              checked={!widget.hidden}
              disabled={busy}
              aria-label={visibleAriaLabel}
              onChange={onVisibilityChange}
            />
          </div>
        </Tooltip>
      </div>
    </article>
  );
};

const isPluginSelectionMissing = (
  widget: GatewayDashboardWidgetConfig,
  pluginWidgets: RegisteredPluginGatewayWidget[],
  pluginPanels: RegisteredPluginPanel[],
): boolean => {
  if (widget.kind === 'plugin_widget') {
    if (!widget.pluginId || !widget.widgetId) {
      return true;
    }
    return !pluginWidgets.some(
      (entry) => entry.pluginId === widget.pluginId && entry.widgetId === widget.widgetId,
    );
  }
  if (widget.kind === 'plugin_panel') {
    if (!widget.widgetId) {
      return true;
    }
    return !pluginPanels.some(
      (entry) =>
        entry.slot === 'usage'
        && entry.panelId === widget.widgetId
        && (!widget.pluginId || entry.pluginId === widget.pluginId),
    );
  }
  return false;
};

const GatewayDashboardCustomizeDrawer: React.FC<GatewayDashboardCustomizeDrawerProps> = ({
  open,
  layout,
  pluginWidgets,
  pluginPanels,
  onClose,
  onLayoutChange,
  onAddWidget,
  onEditWidget,
}) => {
  const { t, i18n } = useTranslation();
  const [draft, setDraft] = React.useState<GatewayDashboardLayout>(
    () => cloneGatewayDashboardLayout(layout),
  );
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<DrawerError | null>(null);

  const busyRef = React.useRef(false);
  const savedLayoutRef = React.useRef<GatewayDashboardLayout>(
    cloneGatewayDashboardLayout(layout),
  );
  const onLayoutChangeRef = React.useRef(onLayoutChange);
  onLayoutChangeRef.current = onLayoutChange;

  const sensors = useSensors(
    useSensor(PointerSensor),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  );

  React.useEffect(() => {
    if (!open) {
      setError(null);
      return;
    }
    if (busyRef.current) {
      return;
    }
    const next = cloneGatewayDashboardLayout(layout);
    savedLayoutRef.current = next;
    setDraft(next);
    setError(null);
  }, [open, layout]);

  const persistLayout = React.useCallback(async (next: GatewayDashboardLayout) => {
    if (busyRef.current) {
      return;
    }
    busyRef.current = true;
    setBusy(true);
    setError(null);
    const previous = cloneGatewayDashboardLayout(savedLayoutRef.current);
    setDraft(next);
    try {
      const saved = await saveGatewayDashboardLayout(next);
      const normalized = cloneGatewayDashboardLayout(saved);
      savedLayoutRef.current = normalized;
      setDraft(normalized);
      onLayoutChangeRef.current(normalized);
    } catch (saveError) {
      const detail = formatPluginError(saveError).trim();
      setError({ kind: 'save', detail });
      setDraft(previous);
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }, []);

  const handleReset = React.useCallback(async () => {
    if (busyRef.current) {
      return;
    }
    busyRef.current = true;
    setBusy(true);
    setError(null);
    const previous = cloneGatewayDashboardLayout(savedLayoutRef.current);
    try {
      const saved = await resetGatewayDashboardLayout();
      const normalized = cloneGatewayDashboardLayout(saved);
      savedLayoutRef.current = normalized;
      setDraft(normalized);
      onLayoutChangeRef.current(normalized);
    } catch (resetError) {
      const detail = formatPluginError(resetError).trim();
      setError({ kind: 'reset', detail });
      setDraft(previous);
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }, []);

  const handleDragEnd = React.useCallback((event: DragEndEvent) => {
    if (busyRef.current) {
      return;
    }
    const { active, over } = event;
    if (!over || active.id === over.id) {
      return;
    }
    const next = reorderDashboardWidgets(draft, String(active.id), String(over.id));
    void persistLayout(next);
  }, [draft, persistLayout]);

  const handleSpanChange = React.useCallback(
    (widgetId: string, span: GatewayDashboardWidgetSpan) => {
      if (busyRef.current) {
        return;
      }
      void persistLayout(updateDashboardWidget(draft, widgetId, { span }));
    },
    [draft, persistLayout],
  );

  const handleVisibilityChange = React.useCallback(
    (widgetId: string, checked: boolean) => {
      if (busyRef.current) {
        return;
      }
      void persistLayout(toggleDashboardWidgetHidden(draft, widgetId, checked ? false : true));
    },
    [draft, persistLayout],
  );

  const handleDelete = React.useCallback(
    (widgetId: string) => {
      if (busyRef.current) {
        return;
      }
      void persistLayout(removeDashboardWidget(draft, widgetId));
    },
    [draft, persistLayout],
  );

  return (
    <Drawer
      open={open}
      onClose={onClose}
      title={t('gateway.page.statistics.dashboard.drawer.title')}
      size={420}
      styles={{ body: { padding: 16 } }}
    >
      <div className={styles.body}>
        <div className={styles.toolbar}>
          <Button
            type="primary"
            icon={<Plus size={14} aria-hidden="true" />}
            onClick={onAddWidget}
            disabled={busy}
          >
            {t('gateway.page.statistics.dashboard.drawer.addWidget')}
          </Button>
          <Popconfirm
            title={t('gateway.page.statistics.dashboard.drawer.confirmResetTitle')}
            description={t('gateway.page.statistics.dashboard.drawer.confirmResetDescription')}
            okText={t('gateway.page.statistics.dashboard.drawer.confirmResetOk')}
            cancelText={t('gateway.page.statistics.dashboard.drawer.confirmResetCancel')}
            onConfirm={() => void handleReset()}
            disabled={busy}
          >
            <Button
              icon={<RotateCcw size={14} aria-hidden="true" />}
              disabled={busy}
            >
              {t('gateway.page.statistics.dashboard.drawer.resetDefault')}
            </Button>
          </Popconfirm>
        </div>

        {error ? (
          <div className={styles.notices}>
            <InlineNotice
              type="error"
              title={error.kind === 'reset'
                ? t('gateway.page.statistics.dashboard.drawer.resetFailed')
                : t('gateway.page.statistics.dashboard.drawer.saveFailed')}
              description={error.detail || undefined}
            />
          </div>
        ) : null}

        {draft.widgets.length === 0 ? (
          <div className={styles.emptyWrap}>
            <Empty
              image={Empty.PRESENTED_IMAGE_SIMPLE}
              description={t('gateway.page.statistics.dashboard.drawer.empty')}
            />
          </div>
        ) : (
          <DndContext
            sensors={sensors}
            collisionDetection={closestCenter}
            modifiers={[restrictToVerticalAxis]}
            onDragEnd={handleDragEnd}
          >
            <SortableContext
              items={draft.widgets.map((widget) => widget.id)}
              strategy={verticalListSortingStrategy}
            >
              <div className={styles.list}>
                {draft.widgets.map((widget) => (
                  <SortableWidgetRow
                    key={widget.id}
                    widget={widget}
                    displayTitle={resolveGatewayWidgetDisplayTitle(t, widget, {
                      language: i18n.language,
                      pluginWidgets,
                      pluginPanels,
                    })}
                    pluginMissing={isPluginSelectionMissing(widget, pluginWidgets, pluginPanels)}
                    busy={busy}
                    onSpanChange={(span) => handleSpanChange(widget.id, span)}
                    onVisibilityChange={(checked) => handleVisibilityChange(widget.id, checked)}
                    onEdit={() => onEditWidget(widget)}
                    onDelete={() => handleDelete(widget.id)}
                  />
                ))}
              </div>
            </SortableContext>
          </DndContext>
        )}
      </div>
    </Drawer>
  );
};

export default GatewayDashboardCustomizeDrawer;
