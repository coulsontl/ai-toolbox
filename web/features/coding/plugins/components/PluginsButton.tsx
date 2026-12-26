import React from 'react';
import { Tooltip } from '@/ui';
import { Blocks } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate } from 'react-router-dom';
import { getLastPluginsPath } from '../utils/pluginNavigation';
import styles from './PluginsButton.module.less';

interface PluginsButtonProps {
  /** Whether the current `/plugins/*` route is represented by an enabled top tab. */
  hasActiveTopTab?: boolean;
  /** Route to open when the button is not already active. */
  targetPath?: string;
}

const PluginsButton: React.FC<PluginsButtonProps> = ({
  hasActiveTopTab = false,
  targetPath,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const location = useLocation();
  const isActive = location.pathname.startsWith('/plugins') && !hasActiveTopTab;

  const handleClick = () => {
    // Stay on the current plugin-center sub-route when already inside the
    // management view, and return to the last management sub-route from a
    // standalone top-bar plugin tab or another module.
    if (isActive) {
      return;
    }
    navigate(targetPath ?? getLastPluginsPath());
  };

  return (
    <Tooltip title={t('plugins.tooltip')}>
      <div
        className={`${styles.pluginsButton} ${isActive ? styles.active : ''}`}
        onClick={handleClick}
      >
        <Blocks className={styles.icon} size={14} />
        <span className={styles.text}>{t('plugins.navLabel')}</span>
      </div>
    </Tooltip>
  );
};

export default PluginsButton;
