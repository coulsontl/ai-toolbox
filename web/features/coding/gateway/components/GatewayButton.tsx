import React from 'react';
import { Tooltip } from '@/ui';
import { Network } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate } from 'react-router-dom';
import { getLastGatewayPath } from '../utils/gatewayNavigation';
import styles from './GatewayButton.module.less';

interface GatewayButtonProps {
  /** Whether the current `/gateway/*` route is represented by an enabled top tab. */
  hasActiveTopTab?: boolean;
  /** Route to open when the button is not already active. */
  targetPath?: string;
}

const GatewayButton: React.FC<GatewayButtonProps> = ({
  hasActiveTopTab = false,
  targetPath,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const location = useLocation();
  const isActive = location.pathname.startsWith('/gateway') && !hasActiveTopTab;

  const handleClick = () => {
    // Stay on the current gateway sub-route when already inside the management
    // view, and return to the last management sub-route from a standalone
    // top-bar gateway tab or another module.
    if (isActive) {
      return;
    }
    navigate(targetPath ?? getLastGatewayPath());
  };

  return (
    <Tooltip title={t('gateway.tooltip')}>
      <div
        className={`${styles.gatewayButton} ${isActive ? styles.active : ''}`}
        onClick={handleClick}
      >
        <Network className={styles.icon} size={14} />
        <span className={styles.text}>{t('gateway.navLabel')}</span>
      </div>
    </Tooltip>
  );
};

export default GatewayButton;
