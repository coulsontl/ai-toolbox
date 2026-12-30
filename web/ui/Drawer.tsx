import React from 'react';
import { Drawer as AntdDrawer, type DrawerProps } from 'antd';
import {
  shouldCloseOnKeepAliveDeactivate,
  useKeepAlive,
} from '@/components/layout/KeepAliveOutlet/context';

export type { DrawerProps };

/**
 * Drawers sit below modals (1000) so an AntD Modal opened while a Drawer is
 * visible always layers above it, regardless of portal mount order.
 */
export const DEFAULT_DRAWER_Z_INDEX = 850;

export interface UiDrawerProps extends DrawerProps {
  /**
   * Called when the surrounding KeepAlive scope deactivates while this drawer
   * is open. Defaults to `onClose`, which may prompt for confirmation.
   */
  onDeactivateClose?: () => void;
}

export const Drawer: React.FC<UiDrawerProps> = ({
  zIndex = DEFAULT_DRAWER_Z_INDEX,
  open,
  onClose,
  onDeactivateClose,
  ...props
}) => {
  const { isActive } = useKeepAlive();
  const isOpen = Boolean(open);
  const previousStateRef = React.useRef({ isActive, open: isOpen });
  const onCloseRef = React.useRef(onClose);
  const onDeactivateCloseRef = React.useRef(onDeactivateClose);
  onCloseRef.current = onClose;
  onDeactivateCloseRef.current = onDeactivateClose;

  React.useEffect(() => {
    const previousState = previousStateRef.current;
    if (
      shouldCloseOnKeepAliveDeactivate(previousState.isActive, isActive, previousState.open)
    ) {
      if (onDeactivateCloseRef.current) {
        onDeactivateCloseRef.current();
      } else {
        onCloseRef.current?.(undefined as unknown as React.MouseEvent);
      }
    }
    previousStateRef.current = { isActive, open: isOpen };
  }, [isActive, isOpen]);

  return (
    <AntdDrawer
      zIndex={zIndex}
      {...props}
      open={isOpen && isActive}
      onClose={onClose}
    />
  );
};

Drawer.displayName = 'Drawer';
