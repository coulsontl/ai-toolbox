import React from 'react';
import { Drawer as AntdDrawer, type DrawerProps } from 'antd';

export type { DrawerProps };

/**
 * Drawers sit below modals (1000) so an AntD Modal opened while a Drawer is
 * visible always layers above it, regardless of portal mount order.
 */
export const DEFAULT_DRAWER_Z_INDEX = 850;

export const Drawer: React.FC<DrawerProps> = ({
  zIndex = DEFAULT_DRAWER_Z_INDEX,
  ...props
}) => <AntdDrawer zIndex={zIndex} {...props} />;

Drawer.displayName = 'Drawer';
