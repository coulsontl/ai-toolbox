/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';

import { readRepoFile } from '../helpers/sourceText.ts';

const modalSource = readRepoFile('web/ui/Modal.tsx');
const tooltipSource = readRepoFile('web/ui/Tooltip.tsx');
const drawerSource = readRepoFile('web/ui/Drawer.tsx');
const uiIndexSource = readRepoFile('web/ui/index.ts');
const appSwitchSource = readRepoFile('web/components/common/AppSwitch/index.tsx');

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
    /<AntdModal \{\.\.\.rest\} centered=\{centered\} width=\{resolvedWidth\} \/>/,
  );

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

test('Drawer wrapper defaults zIndex to 850 and forwards props', () => {
  assert.match(
    drawerSource,
    /import \{ Drawer as AntdDrawer, type DrawerProps \} from 'antd';/,
  );
  assert.match(drawerSource, /export type \{ DrawerProps \};/);
  assert.match(drawerSource, /export const DEFAULT_DRAWER_Z_INDEX = 850;/);
  assert.match(drawerSource, /\{\s*zIndex = DEFAULT_DRAWER_Z_INDEX,\s*\.\.\.props\s*\}/);
  assert.match(drawerSource, /<AntdDrawer zIndex=\{zIndex\} \{\.\.\.props\} \/>/);
  assert.match(drawerSource, /Drawer\.displayName = 'Drawer';/);
});

test('@/ui exports the Drawer wrapper from ./Drawer instead of antd', () => {
  const exportedNames = collectReexportedNames(uiIndexSource);
  assert.ok(exportedNames.has('Drawer'), '@/ui should export Drawer');
  assert.ok(exportedNames.has('DEFAULT_DRAWER_Z_INDEX'), '@/ui should export DEFAULT_DRAWER_Z_INDEX');
  assert.ok(exportedNames.has('DrawerProps'), '@/ui should export type DrawerProps');
  assert.match(uiIndexSource, /export \{ DEFAULT_DRAWER_Z_INDEX, Drawer \} from '\.\/Drawer';/);
  assert.match(uiIndexSource, /export type \{ DrawerProps \} from '\.\/Drawer';/);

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
    ['<GitPickModal'],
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
