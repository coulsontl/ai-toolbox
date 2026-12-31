/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';
import ts from 'typescript';
import vm from 'node:vm';

import { readRepoFile, sliceBetween } from '../helpers/sourceText.ts';

const modalSource = readRepoFile('web/ui/Modal.tsx');
const tooltipSource = readRepoFile('web/ui/Tooltip.tsx');
const drawerSource = readRepoFile('web/ui/Drawer.tsx');
const uiIndexSource = readRepoFile('web/ui/index.ts');
const appSwitchSource = readRepoFile('web/components/common/AppSwitch/index.tsx');
const keepAliveContextSource = readRepoFile(
  'web/components/layout/KeepAliveOutlet/context.tsx',
);
const keepAliveIndexSource = readRepoFile(
  'web/components/layout/KeepAliveOutlet/index.tsx',
);
const pluginsPageSource = readRepoFile('web/features/coding/plugins/pages/PluginsPage.tsx');
const pluginWorkbenchPageSource = readRepoFile(
  'web/features/coding/plugins/pages/PluginWorkbenchPage.tsx',
);
const pluginToolsCenterViewSource = readRepoFile(
  'web/features/coding/plugins/components/PluginToolsCenterView.tsx',
);
const pluginAccountsViewSource = readRepoFile(
  'web/features/coding/plugins/components/PluginAccountsView.tsx',
);
const pluginPersonasViewSource = readRepoFile(
  'web/features/coding/plugins/components/PluginPersonasView.tsx',
);
const personaEditorDrawerSource = readRepoFile(
  'web/features/coding/plugins/components/PersonaEditorDrawer.tsx',
);
const managementControlsSource = readRepoFile(
  'web/features/coding/shared/management/ManagementControls.tsx',
);
const skillConflictModalSource = readRepoFile(
  'web/features/coding/skills/components/modals/SkillConflictModal.tsx',
);

function collectReexportedNames(source: string): Set<string> {
  const names = new Set<string>();
  const exportPattern = /export\s+(?:type\s+)?\{([^}]+)\}\s+from\s+['"][^'"]+['"]/g;
  for (const match of source.matchAll(exportPattern)) {
    for (const rawSpecifier of match[1].split(',')) {
      const specifier = rawSpecifier.trim().replace(/^type\s+/, '');
      if (!specifier) {
        continue;
      }
      const parts = specifier.split(/\s+as\s+/);
      names.add((parts[1] ?? parts[0]).trim());
    }
  }
  return names;
}

test('Modal exports antd statics and maps presets to shared widths with centered default', () => {
  assert.match(
    modalSource,
    /export type ModalPreset = 'form' \| 'preview' \| 'compact' \| 'confirm';/,
  );
  assert.match(modalSource, /export interface UiModalProps extends ModalProps \{/);
  assert.match(
    modalSource,
    /import \{ Modal as AntdModal, type ModalProps \} from 'antd';/,
  );
  assert.match(modalSource, /from '@\/components\/common\/modalLayout';/);
  assert.match(modalSource, /from '@\/components\/common\/configPreviewLayout';/);

  assert.match(modalSource, /form: STANDARD_FORM_MODAL_WIDTH,/);
  assert.match(modalSource, /preview: CONFIG_PREVIEW_MODAL_WIDTH,/);
  assert.match(modalSource, /compact: 520,/);
  assert.match(modalSource, /confirm: 440,/);
  assert.match(modalSource, /centered = true,/);
  assert.match(
    modalSource,
    /const resolvedWidth = width \?\? \(preset \? MODAL_PRESET_WIDTH\[preset\] : undefined\);/,
  );
  assert.match(
    modalSource,
    /<AntdModal\s+\{\.\.\.rest\}\s+open=\{isOpen && isActive\}\s+onCancel=\{onCancel\}\s+centered=\{centered\}\s+width=\{resolvedWidth\}\s+\/>/,
  );
  assert.match(
    modalSource,
    /import \{\s*shouldCloseOnKeepAliveDeactivate,\s*useKeepAlive,\s*\} from '@\/components\/layout\/KeepAliveOutlet\/context';/,
  );
  assert.match(modalSource, /const \{ isActive \} = useKeepAlive\(\);/);
  assert.match(modalSource, /const isOpen = Boolean\(open\);/);
  assert.match(modalSource, /const previousStateRef = React\.useRef\(\{ isActive, open: isOpen \}\);/);
  assert.match(modalSource, /const onCancelRef = React\.useRef\(onCancel\);/);
  assert.match(modalSource, /onCancelRef\.current = onCancel;/);
  assert.match(
    modalSource,
    /shouldCloseOnKeepAliveDeactivate\(previousState\.isActive, isActive, previousState\.open\)/,
  );
  assert.match(
    modalSource,
    /onCancelRef\.current\?\.\(undefined as unknown as React\.MouseEvent<HTMLButtonElement>\);/,
  );
  assert.match(modalSource, /previousStateRef\.current = \{ isActive, open: isOpen \};/);

  assert.match(modalSource, /export const Modal = Object\.assign\(ModalComponent, \{/);
  const modalStatics = [
    'confirm',
    'info',
    'success',
    'error',
    'warning',
    'warn',
    'useModal',
    'destroyAll',
    'config',
    '_InternalPanelDoNotUseOrYouWillBeFired',
  ];
  for (const staticName of modalStatics) {
    assert.match(
      modalSource,
      new RegExp(`\\b${staticName}: AntdModal\\.${staticName},`),
      `Modal should preserve AntdModal.${staticName}`,
    );
  }
  assert.match(
    modalSource,
    /satisfies AntdModalStatics\) as typeof ModalComponent & AntdModalStatics;/,
  );
});

test('Tooltip wrapper defaults mouseEnterDelay and forwards props/ref', () => {
  assert.match(
    tooltipSource,
    /export const Tooltip = React\.forwardRef<\s*React\.ComponentRef<typeof AntdTooltip>,\s*TooltipProps\s*>/,
  );
  assert.match(tooltipSource, /\{ mouseEnterDelay = 0\.25, \.\.\.props \}, ref\)/);
  assert.match(
    tooltipSource,
    /<AntdTooltip ref=\{ref\} mouseEnterDelay=\{mouseEnterDelay\} \{\.\.\.props\} \/>/,
  );
});

test('Drawer wrapper defaults zIndex to 850, hides and closes on KeepAlive deactivation', () => {
  assert.match(
    drawerSource,
    /import \{ Drawer as AntdDrawer, type DrawerProps \} from 'antd';/,
  );
  assert.match(
    drawerSource,
    /import \{\s*shouldCloseOnKeepAliveDeactivate,\s*useKeepAlive,\s*\} from '@\/components\/layout\/KeepAliveOutlet\/context';/,
  );
  assert.match(drawerSource, /export type \{ DrawerProps \};/);
  assert.match(drawerSource, /export const DEFAULT_DRAWER_Z_INDEX = 850;/);
  assert.match(drawerSource, /export interface UiDrawerProps extends DrawerProps \{/);
  assert.match(drawerSource, /onDeactivateClose\?: \(\) => void;/);
  assert.match(
    drawerSource,
    /\{\s*zIndex = DEFAULT_DRAWER_Z_INDEX,\s*open,\s*onClose,\s*onDeactivateClose,\s*\.\.\.props\s*\}/,
  );
  assert.match(drawerSource, /const \{ isActive \} = useKeepAlive\(\);/);
  assert.match(drawerSource, /const isOpen = Boolean\(open\);/);
  assert.match(drawerSource, /const previousStateRef = React\.useRef\(\{ isActive, open: isOpen \}\);/);
  assert.match(drawerSource, /const onCloseRef = React\.useRef\(onClose\);/);
  assert.match(drawerSource, /const onDeactivateCloseRef = React\.useRef\(onDeactivateClose\);/);
  assert.match(drawerSource, /onCloseRef\.current = onClose;/);
  assert.match(drawerSource, /onDeactivateCloseRef\.current = onDeactivateClose;/);
  assert.match(
    drawerSource,
    /shouldCloseOnKeepAliveDeactivate\(previousState\.isActive, isActive, previousState\.open\)/,
  );
  assert.match(
    drawerSource,
    /if \(onDeactivateCloseRef\.current\) \{\s*onDeactivateCloseRef\.current\(\);\s*\} else \{\s*onCloseRef\.current\?\.\(undefined as unknown as React\.MouseEvent\);\s*\}/,
  );
  assert.match(drawerSource, /previousStateRef\.current = \{ isActive, open: isOpen \};/);
  assert.match(
    drawerSource,
    /<AntdDrawer\s+zIndex=\{zIndex\}\s+\{\.\.\.props\}\s+open=\{isOpen && isActive\}\s+onClose=\{onClose\}\s+\/>/,
  );
  assert.match(drawerSource, /Drawer\.displayName = 'Drawer';/);
});

test('@/ui exports the Drawer wrapper from ./Drawer instead of antd', () => {
  const exportedNames = collectReexportedNames(uiIndexSource);
  assert.ok(exportedNames.has('Drawer'), '@/ui should export Drawer');
  assert.ok(exportedNames.has('DEFAULT_DRAWER_Z_INDEX'), '@/ui should export DEFAULT_DRAWER_Z_INDEX');
  assert.ok(exportedNames.has('DrawerProps'), '@/ui should export type DrawerProps');
  assert.ok(exportedNames.has('UiDrawerProps'), '@/ui should export type UiDrawerProps');
  assert.match(uiIndexSource, /export \{ DEFAULT_DRAWER_Z_INDEX, Drawer \} from '\.\/Drawer';/);
  assert.match(uiIndexSource, /export type \{ DrawerProps, UiDrawerProps \} from '\.\/Drawer';/);

  for (const match of uiIndexSource.matchAll(
    /export\s+(?:type\s+)?\{([^}]+)\}\s+from\s+'antd';/g,
  )) {
    const reexported = match[1].split(',').map((raw) => raw.trim().replace(/^type\s+/, ''));
    assert.equal(
      reexported.includes('Drawer') || reexported.includes('DrawerProps'),
      false,
      '@/ui must not re-export antd Drawer / DrawerProps directly',
    );
  }
});

test('@/ui exports the layered gateway without exposing Segmented', () => {
  const exportedNames = collectReexportedNames(uiIndexSource);

  const requiredValueExports = [
    // Tier 1.
    'AppButton',
    'AppIconButton',
    'AppSwitch',
    'AppInput',
    'AppSearchInput',
    'ImeSafeInput',
    'ImeSafeAutoComplete',
    'SegmentedTabs',
    'InlineNotice',
    'Modal',
    'STANDARD_FORM_MODAL_WIDTH',
    'PROMPT_EDITOR_MODAL_HEIGHT',
    'PROMPT_EDITOR_MODAL_MULTI_TARGET_HEIGHT',
    'COMMON_CONFIG_EDITOR_HEIGHT',
    'COMMON_CONFIG_FORM_EDITOR_HEIGHT',
    'CONFIG_PREVIEW_MODAL_WIDTH',
    'CONFIG_PREVIEW_EDITOR_HEIGHT',
    'CONFIG_PREVIEW_TABS_EDITOR_HEIGHT',
    'CONFIG_PREVIEW_TABS_HINT_EDITOR_HEIGHT',
    // Tier 2.
    'Tooltip',
    'Button',
    'Input',
    'InputNumber',
    'Select',
    'Switch',
    'Tag',
    'Drawer',
    'Table',
    'Card',
    'Collapse',
    'Dropdown',
    // Tier 3.
    'Form',
    'Space',
    'Typography',
    'Spin',
    'Empty',
    'Checkbox',
    'Radio',
    'Popconfirm',
    'Popover',
    'Divider',
    'App',
    'message',
    'Alert',
    'Descriptions',
    'Progress',
    'List',
    'Tabs',
    'DatePicker',
    'TimePicker',
    'Row',
    'Col',
    'Menu',
    'Badge',
    'Slider',
    'Pagination',
    'Image',
    'Upload',
    'AutoComplete',
    'theme',
    'ConfigProvider',
  ];
  for (const exportName of requiredValueExports) {
    assert.ok(exportedNames.has(exportName), `@/ui should export ${exportName}`);
  }

  const requiredTypeExports = [
    'AppButtonProps',
    'AppIconButtonProps',
    'AppSwitchProps',
    'AppInputProps',
    'AppSearchInputProps',
    'SegmentedTabsOption',
    'SegmentedTabsProps',
    'InlineNoticeProps',
    'ModalPreset',
    'ModalProps',
    'UiModalProps',
    'TooltipProps',
    'AutoCompleteProps',
    'ButtonProps',
    'CardProps',
    'CollapseProps',
    'DrawerProps',
    'UiDrawerProps',
    'DropdownProps',
    'FormInstance',
    'FormListFieldData',
    'FormProps',
    'InputNumberProps',
    'InputProps',
    'InputRef',
    'MenuProps',
    'PopconfirmProps',
    'PopoverProps',
    'RadioChangeEvent',
    'SelectProps',
    'SwitchProps',
    'TableProps',
    'TabsProps',
    'TagProps',
    'ThemeConfig',
    'UploadProps',
    'ColumnsType',
    'ColumnType',
    'TablePaginationConfig',
  ];
  for (const exportName of requiredTypeExports) {
    assert.ok(exportedNames.has(exportName), `@/ui should export type ${exportName}`);
  }

  assert.equal(exportedNames.has('Segmented'), false, '@/ui must not export Segmented');
});

test('AppSwitch accepts omitted checked and defaults to false', () => {
  assert.match(appSwitchSource, /checked\?: boolean;/);
  assert.match(appSwitchSource, /\{\s*checked = false,/);
  assert.match(appSwitchSource, /aria-checked=\{checked\}/);
  assert.match(appSwitchSource, /onChange\?\.\(!checked, event\);/);
});

function assertModalsNestedInsideParentModal(
  source: string,
  label: string,
  childMarkers: string[],
  afterMarker: string,
): void {
  const tokenPattern = /<Modal\b|<\/Modal>/g;
  let depth = 0;
  let outerStart = -1;
  let outerEnd = -1;
  for (const match of source.matchAll(tokenPattern)) {
    const index = match.index ?? 0;
    if (match[0].startsWith('</')) {
      depth -= 1;
      assert.ok(depth >= 0, `${label}: unbalanced </Modal>`);
      if (depth === 0) {
        assert.equal(
          outerEnd,
          -1,
          `${label}: parent Modal must close after all child modals (no sibling sibling-level Modal outside parent)`,
        );
        outerEnd = index;
      }
    } else {
      depth += 1;
      if (depth === 1) {
        assert.equal(
          outerStart,
          -1,
          `${label}: parent Modal must be the only top-level Modal`,
        );
        assert.equal(
          outerEnd,
          -1,
          `${label}: found a top-level Modal sibling after the parent Modal closed`,
        );
        outerStart = index;
      }
    }
  }
  assert.equal(depth, 0, `${label}: unbalanced <Modal>`);
  assert.ok(outerStart >= 0 && outerEnd > outerStart, `${label}: missing parent Modal`);

  const afterIndex = source.indexOf(afterMarker);
  assert.ok(afterIndex > outerStart, `${label}: missing marker ${afterMarker}`);

  for (const childMarker of childMarkers) {
    let searchFrom = 0;
    let found = false;
    while (true) {
      const childIndex = source.indexOf(childMarker, searchFrom);
      if (childIndex === -1) break;
      found = true;
      assert.ok(
        childIndex > afterIndex && childIndex < outerEnd,
        `${label}: ${childMarker} must be nested inside parent <Modal> after ${afterMarker}`,
      );
      searchFrom = childIndex + childMarker.length;
    }
    assert.ok(found, `${label}: expected to find ${childMarker}`);
  }
}

test('SkillConflictModal inherits the parent modal ZIndexContext instead of a hardcoded zIndex', () => {
  assert.equal(/zIndex=/.test(skillConflictModalSource), false);
});

test('Modal-on-Modal children are nested inside their parent Modal to inherit ZIndexContext', () => {
  assertModalsNestedInsideParentModal(
    readRepoFile('web/features/settings/components/SSHSyncModal.tsx'),
    'SSHSyncModal',
    ['<SSHConnectionModal', '<SSHFileMappingModal'],
    '</Spin>',
  );
  assertModalsNestedInsideParentModal(
    readRepoFile('web/features/settings/components/WSLSyncModal.tsx'),
    'WSLSyncModal',
    ['<FileMappingModal'],
    '</Spin>',
  );
  assertModalsNestedInsideParentModal(
    readRepoFile('web/features/settings/components/BackupSettingsModal.tsx'),
    'BackupSettingsModal',
    ['open={customEntryModalOpen}', 'open={filterRuleModalOpen}'],
    '</Form>',
  );
  assertModalsNestedInsideParentModal(
    readRepoFile('web/features/coding/skills/components/modals/AddSkillModal.tsx'),
    'AddSkillModal',
    ['<GitPickModal', '{conflictModal}'],
    '</Spin>',
  );
  assertModalsNestedInsideParentModal(
    readRepoFile('web/features/coding/skills/components/modals/ImportModal.tsx'),
    'ImportModal',
    ['{conflictModal}'],
    '</Spin>',
  );
  assertModalsNestedInsideParentModal(
    readRepoFile('web/features/coding/skills/components/SkillsModal.tsx'),
    'SkillsModal',
    [
      '<AddSkillModal',
      '<ImportModal',
      '<SkillsSettingsModal',
      '<DeleteConfirmModal',
      '<NewToolsModal',
      '<SkillMetadataModal',
      '<SkillGroupsModal',
      '<SkillInventoryModal',
    ],
    'styles.content',
  );
});

function loadShouldCloseOnKeepAliveDeactivate(): (
  wasActive: boolean,
  isActive: boolean,
  wasOpen: boolean,
) => boolean {
  const sourceFile = ts.createSourceFile(
    'context.tsx',
    keepAliveContextSource,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  let helperText: string | undefined;
  const visit = (node: ts.Node) => {
    if (
      ts.isFunctionDeclaration(node)
      && node.name?.text === 'shouldCloseOnKeepAliveDeactivate'
    ) {
      // Drop the `export` modifier so the declaration runs as a plain script.
      helperText = node.getText(sourceFile).replace(/^export\s+/, '');
    }
    ts.forEachChild(node, visit);
  };
  visit(sourceFile);
  assert.ok(helperText, 'shouldCloseOnKeepAliveDeactivate should remain a source-level helper');

  const compiled = ts.transpileModule(
    `${helperText}\n({ shouldCloseOnKeepAliveDeactivate });`,
    { compilerOptions: { target: ts.ScriptTarget.ES2022 } },
  ).outputText;
  return (vm.runInNewContext(compiled) as {
    shouldCloseOnKeepAliveDeactivate: (
      wasActive: boolean,
      isActive: boolean,
      wasOpen: boolean,
    ) => boolean;
  }).shouldCloseOnKeepAliveDeactivate;
}

test('shouldCloseOnKeepAliveDeactivate only closes on active -> inactive while open', () => {
  const shouldClose = loadShouldCloseOnKeepAliveDeactivate();
  assert.equal(shouldClose(true, false, true), true);
  assert.equal(shouldClose(true, false, false), false);
  assert.equal(shouldClose(true, true, true), false);
  assert.equal(shouldClose(true, true, false), false);
  assert.equal(shouldClose(false, false, true), false);
  assert.equal(shouldClose(false, false, false), false);
  assert.equal(shouldClose(false, true, true), false);
  assert.equal(shouldClose(false, true, false), false);
});

test('KeepAlive context is isolated from @/ui and routes, and KeepAliveScope ANDs parent activity', () => {
  // Drawer / Modal import this module while @/ui exports them, so it must not
  // import @/ui or route config back (would create a circular dependency).
  assert.match(keepAliveContextSource, /^import React from 'react';/);
  assert.equal(/from ['"]@\/ui['"]/.test(keepAliveContextSource), false);
  assert.equal(/from ['"]@\/app\//.test(keepAliveContextSource), false);
  assert.equal(/from ['"]react-router-dom['"]/.test(keepAliveContextSource), false);
  assert.equal(keepAliveContextSource.match(/^import /gm)?.length, 1);

  assert.match(
    keepAliveContextSource,
    /export const KeepAliveContext = React\.createContext<KeepAliveContextValue>\(\{/,
  );
  assert.match(
    keepAliveContextSource,
    /isActive: true,\s*getScrollTop: \(\) => 0,\s*rememberScrollPosition: \(\) => 0,/,
  );
  assert.match(
    keepAliveContextSource,
    /export const useKeepAlive = \(\) => React\.useContext\(KeepAliveContext\);/,
  );
  assert.match(
    keepAliveContextSource,
    /export const KeepAliveScope: React\.FC<\{ active: boolean; children: React\.ReactNode \}> = \(\{/,
  );
  assert.match(keepAliveContextSource, /const parent = useKeepAlive\(\);/);
  assert.match(keepAliveContextSource, /const effectiveActive = parent\.isActive && active;/);
  assert.match(keepAliveContextSource, /isActive: effectiveActive,/);
  assert.match(keepAliveContextSource, /getScrollTop: parent\.getScrollTop,/);
  assert.match(keepAliveContextSource, /rememberScrollPosition: parent\.rememberScrollPosition,/);
  assert.match(keepAliveContextSource, /<KeepAliveContext\.Provider value=\{contextValue\}>/);

  assert.match(keepAliveIndexSource, /import \{ KeepAliveContext \} from '\.\/context';/);
  assert.match(
    keepAliveIndexSource,
    /export \{ KeepAliveScope, shouldCloseOnKeepAliveDeactivate, useKeepAlive \} from '\.\/context';/,
  );
});

test('nested keep-alive tabs are wrapped in KeepAliveScope', () => {
  assert.match(
    pluginsPageSource,
    /import \{ KeepAliveScope, useKeepAlive \} from '@\/components\/layout\/KeepAliveOutlet';/,
  );
  const keepAliveTabs = [
    'installed',
    'accounts',
    'routes',
    'tools',
    'api-keys',
    'personas',
    'tasks',
    'market',
    'runtime',
    'logs',
  ];
  for (const tab of keepAliveTabs) {
    assert.match(
      pluginsPageSource,
      new RegExp(`<KeepAliveScope active=\\{!isPageRoute && activeTab === '${tab}'\\}>`),
      `PluginsPage should scope the ${tab} keep-alive tab`,
    );
  }
  assert.match(
    pluginToolsCenterViewSource,
    /import \{ KeepAliveScope \} from '@\/components\/layout\/KeepAliveOutlet';/,
  );
  assert.match(pluginToolsCenterViewSource, /<KeepAliveScope active=\{toolTab === 'search'\}>/);
  assert.match(pluginToolsCenterViewSource, /<KeepAliveScope active=\{toolTab === 'mcp'\}>/);
  assert.match(
    pluginWorkbenchPageSource,
    /import \{ KeepAliveScope, useKeepAlive \} from '@\/components\/layout\/KeepAliveOutlet';/,
  );
  assert.match(
    pluginWorkbenchPageSource,
    /<KeepAliveScope key=\{entry\.key\} active=\{tabVisible\}>\s*<ExtensionTabFrame/,
  );
});

test('provider detail drawer relies on KeepAlive deactivation instead of the active prop', () => {
  assert.match(
    pluginAccountsViewSource,
    /<PluginProviderDetailDrawer\s+open=\{Boolean\(selectedPluginProvider\)\}/,
  );
  assert.equal(
    /open=\{active && Boolean\(selectedPluginProvider\)\}/.test(pluginAccountsViewSource),
    false,
  );
});

test('PersonaEditorDrawer force-closes without the discard confirm on KeepAlive deactivation', () => {
  assert.match(personaEditorDrawerSource, /onForceClose\?: \(\) => void;/);
  assert.match(personaEditorDrawerSource, /\{\s*open,\s*isNew,/);
  assert.match(personaEditorDrawerSource, /^\s*onForceClose,$/m);
  assert.match(
    personaEditorDrawerSource,
    /<Drawer\s+open=\{open\}\s+size=\{820\}\s+onClose=\{onClose\}\s+onDeactivateClose=\{onForceClose\}/,
  );

  assert.match(
    pluginPersonasViewSource,
    /const closeEditorImmediately = \(\) => \{\s*if \(saving \|\| deleting\) \{\s*return;\s*\}\s*setEditorOpen\(false\);\s*setIsNew\(false\);\s*setSelectedId\(null\);\s*setDraft\(EMPTY_PERSONA_DRAFT\);\s*resetFrontmatterHint\(\);\s*setFormError\(null\);\s*\};/,
  );
  assert.match(pluginPersonasViewSource, /confirmDiscard\(closeEditorImmediately\);/);
  assert.match(pluginPersonasViewSource, /onForceClose=\{closeEditorImmediately\}/);
});

test('ManagementMenu closes and unmounts its portal when KeepAlive deactivates', () => {
  const managementMenuSource = sliceBetween(
    managementControlsSource,
    'export const ManagementMenu',
    'interface ManagementCheckboxProps',
  );
  assert.match(managementMenuSource, /const \{ isActive \} = useKeepAlive\(\);/);
  assert.match(
    managementMenuSource,
    /React\.useEffect\(\(\) => \{\s*if \(!isActive && open\) \{\s*setOpen\(false\);\s*\}\s*\}, \[isActive, open\]\);/,
  );
  assert.match(managementMenuSource, /\{open && isActive && createPortal\(/);
});
