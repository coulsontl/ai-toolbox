import React from 'react';
import { App, Drawer } from 'antd';
import { ChevronDown, ChevronRight, RefreshCw, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  clearPluginTaskRuns,
  listPluginTaskRuns,
  type PluginTaskRun,
  type PluginTaskView,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  formatTaskDuration,
  formatTaskTimestamp,
  taskStatusLabel,
  taskTriggerLabel,
} from '../utils/taskHelpers';
import styles from './TaskOverlays.module.less';

interface TaskRunsDrawerProps {
  open: boolean;
  task: PluginTaskView | null;
  onClose: () => void;
}

const TaskRunsDrawer: React.FC<TaskRunsDrawerProps> = ({ open, task, onClose }) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();
  const [runs, setRuns] = React.useState<PluginTaskRun[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [expandedId, setExpandedId] = React.useState<string | null>(null);

  const loadRuns = React.useCallback(async () => {
    if (!task) return;
    setLoading(true);
    try {
      const result = await listPluginTaskRuns(task.id, 50);
      setRuns(result);
      setError(null);
    } catch (loadError) {
      setError(formatPluginError(loadError));
    } finally {
      setLoading(false);
    }
  }, [task?.id]);

  React.useEffect(() => {
    if (!open || !task) {
      setRuns([]);
      setError(null);
      setExpandedId(null);
      return;
    }
    setExpandedId(null);
    void loadRuns();
  }, [loadRuns, open, task?.id]);

  const handleClear = () => {
    if (!task) return;
    modal.confirm({
      title: t('plugins.tasks.runs.clearConfirmTitle'),
      content: t('plugins.tasks.runs.clearConfirmContent', { name: task.name }),
      okText: t('plugins.tasks.runs.clear'),
      cancelText: t('plugins.tasks.config.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await clearPluginTaskRuns(task.id);
          setRuns([]);
          setExpandedId(null);
          message.success(t('plugins.tasks.runs.cleared'));
        } catch (clearError) {
          message.error(
            t('plugins.tasks.runs.clearFailed', { error: formatPluginError(clearError) }),
          );
        }
      },
    });
  };

  const statusClass = (status: string): string => {
    switch (status) {
      case 'running':
        return styles.runStatusRunning;
      case 'success':
        return styles.runStatusSuccess;
      case 'failed':
        return styles.runStatusFailed;
      case 'cancelled':
        return styles.runStatusCancelled;
      case 'skipped':
        return styles.runStatusSkipped;
      default:
        return '';
    }
  };

  return (
    <Drawer
      open={open && Boolean(task)}
      size={640}
      onClose={onClose}
      rootClassName={styles.drawerRoot}
      title={task
        ? t('plugins.tasks.runs.titleWithTask', { name: task.name })
        : t('plugins.tasks.runs.title')}
      styles={{
        body: {
          display: 'flex',
          flexDirection: 'column',
        },
      }}
    >
      <div className={styles.drawerContent}>
        <div className={styles.runsToolbar}>
          <span className={styles.runsToolbarMeta}>
            {t('plugins.tasks.runs.count', { count: runs.length })}
          </span>
          <div className={styles.footerActions}>
            <button
              type="button"
              className={styles.actionButton}
              onClick={() => void loadRuns()}
              disabled={loading}
            >
              <RefreshCw size={14} className={loading ? styles.spin : undefined} aria-hidden="true" />
              <span>{t('plugins.tasks.runs.refresh')}</span>
            </button>
            <button
              type="button"
              className={styles.dangerButton}
              onClick={handleClear}
              disabled={loading || runs.length === 0}
            >
              <Trash2 size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.runs.clear')}</span>
            </button>
          </div>
        </div>

        {error ? (
          <InlineNotice
            type="error"
            title={t('plugins.tasks.runs.loadFailed', { error })}
            action={(
              <button type="button" className={styles.textButton} onClick={() => void loadRuns()}>
                {t('plugins.tasks.runs.retry')}
              </button>
            )}
          />
        ) : null}

        {!error && !loading && runs.length === 0 ? (
          <div className={styles.runEmpty}>{t('plugins.tasks.runs.empty')}</div>
        ) : null}

        {runs.length > 0 ? (
          <div className={styles.runList}>
            {runs.map((run) => {
              const expanded = expandedId === run.id;
              const messageText = run.error || run.message;
              return (
                <div
                  className={expanded ? `${styles.runItem} ${styles.runItemExpanded}` : styles.runItem}
                  key={run.id}
                >
                  <button
                    type="button"
                    className={styles.runHeader}
                    aria-expanded={expanded}
                    onClick={() => setExpandedId(expanded ? null : run.id)}
                  >
                    <span className={styles.runHeaderMain}>
                      <span className={styles.runTitleRow}>
                        <span className={`${styles.runStatus} ${statusClass(run.status)}`}>
                          {taskStatusLabel(run.status, t)}
                        </span>
                        <span className={styles.runTrigger}>
                          {taskTriggerLabel(run.trigger, t)}
                        </span>
                        <span className={styles.runMeta}>
                          {formatTaskTimestamp(run.startedAt, i18n.language)}
                        </span>
                        <span className={styles.runDuration}>
                          {formatTaskDuration(run.durationMs)}
                        </span>
                      </span>
                      {messageText ? (
                        <span
                          className={run.error ? styles.runMessageError : styles.runMessage}
                          title={messageText}
                        >
                          {messageText}
                        </span>
                      ) : null}
                    </span>
                    <span className={styles.runChevron} aria-hidden="true">
                      {expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                    </span>
                  </button>
                  {expanded ? (
                    <div className={styles.runOutput}>
                      {run.error ? (
                        <InlineNotice type="error" title={run.error} />
                      ) : null}
                      {run.output ? (
                        <pre className={styles.runOutputPre}>{run.output}</pre>
                      ) : (
                        <span className={styles.runMessage}>{t('plugins.tasks.runs.noOutput')}</span>
                      )}
                    </div>
                  ) : null}
                </div>
              );
            })}
          </div>
        ) : null}
      </div>
    </Drawer>
  );
};

export default TaskRunsDrawer;
