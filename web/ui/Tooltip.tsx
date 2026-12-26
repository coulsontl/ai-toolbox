import React from 'react';
import { Tooltip as AntdTooltip, type TooltipProps } from 'antd';

export type { TooltipProps };

export const Tooltip = React.forwardRef<
  React.ComponentRef<typeof AntdTooltip>,
  TooltipProps
>(({ mouseEnterDelay = 0.25, ...props }, ref) => (
  <AntdTooltip ref={ref} mouseEnterDelay={mouseEnterDelay} {...props} />
));

Tooltip.displayName = 'Tooltip';
