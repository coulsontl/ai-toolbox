import React from 'react';

export interface KeepAliveContextValue {
  isActive: boolean;
  getScrollTop: () => number;
  rememberScrollPosition: () => number;
}

export const KeepAliveContext = React.createContext<KeepAliveContextValue>({
  isActive: true,
  getScrollTop: () => 0,
  rememberScrollPosition: () => 0,
});

/**
 * 页面组件可通过此 hook 感知当前是否处于活跃状态（可见）。
 * 典型用法：页面从隐藏切回可见时触发数据刷新。
 */
export const useKeepAlive = () => React.useContext(KeepAliveContext);

/**
 * 嵌套保活作用域：供二级/三级 `display: none` 保活子 Tab 使用。
 * 只有父级与自身同时活跃时，子级才视为活跃；滚动位置能力沿用父级。
 */
export const KeepAliveScope: React.FC<{ active: boolean; children: React.ReactNode }> = ({
  active,
  children,
}) => {
  const parent = useKeepAlive();
  const effectiveActive = parent.isActive && active;
  const contextValue = React.useMemo<KeepAliveContextValue>(() => ({
    isActive: effectiveActive,
    getScrollTop: parent.getScrollTop,
    rememberScrollPosition: parent.rememberScrollPosition,
  }), [effectiveActive, parent.getScrollTop, parent.rememberScrollPosition]);

  return (
    <KeepAliveContext.Provider value={contextValue}>
      {children}
    </KeepAliveContext.Provider>
  );
};

/**
 * 保活失活时是否需要直接关闭 Portal 浮层（Drawer / Modal）。
 */
export function shouldCloseOnKeepAliveDeactivate(
  wasActive: boolean,
  isActive: boolean,
  wasOpen: boolean,
): boolean {
  return wasActive && !isActive && wasOpen;
}
