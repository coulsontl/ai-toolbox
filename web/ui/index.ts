/**
 * Single UI export gateway for business code (`@/ui`).
 *
 * Tier 1: AI Toolbox-owned primitives, modal wrapper and layout constants.
 * Tier 2: Semantic defaults over Ant Design components.
 * Tier 3: Transparent Ant Design pass-throughs and shared types.
 */

// Tier 1: AI Toolbox-owned primitives and layout constants.
export { AppButton, AppIconButton } from '@/components/common/AppButton';
export type {
  AppButtonProps,
  AppButtonSize,
  AppButtonVariant,
  AppIconButtonProps,
} from '@/components/common/AppButton';

export { AppSwitch } from '@/components/common/AppSwitch';
export type { AppSwitchProps, AppSwitchSize } from '@/components/common/AppSwitch';

export { AppInput, AppSearchInput } from '@/components/common/AppInput';
export type {
  AppInputProps,
  AppInputSize,
  AppSearchInputProps,
} from '@/components/common/AppInput';

export { default as ImeSafeInput } from '@/components/common/ImeSafeInput';
export { default as ImeSafeAutoComplete } from '@/components/common/ImeSafeAutoComplete';

export { SegmentedTabs } from '@/components/common/SegmentedTabs';
export type {
  SegmentedTabsOption,
  SegmentedTabsProps,
} from '@/components/common/SegmentedTabs';

export { default as InlineNotice } from '@/components/common/InlineNotice';
export type {
  InlineNoticeProps,
  InlineNoticeType,
} from '@/components/common/InlineNotice';

export { Modal } from './Modal';
export type { ModalPreset, ModalProps, UiModalProps } from './Modal';

export {
  CONFIG_PREVIEW_EDITOR_HEIGHT,
  CONFIG_PREVIEW_MODAL_WIDTH,
  CONFIG_PREVIEW_TABS_EDITOR_HEIGHT,
  CONFIG_PREVIEW_TABS_HINT_EDITOR_HEIGHT,
} from '@/components/common/configPreviewLayout';

export {
  COMMON_CONFIG_EDITOR_HEIGHT,
  COMMON_CONFIG_FORM_EDITOR_HEIGHT,
  PROMPT_EDITOR_MODAL_HEIGHT,
  PROMPT_EDITOR_MODAL_MULTI_TARGET_HEIGHT,
  STANDARD_FORM_MODAL_WIDTH,
} from '@/components/common/modalLayout';

// Tier 2: Semantic default wrappers.
export { Tooltip } from './Tooltip';
export type { TooltipProps } from './Tooltip';

export { DEFAULT_DRAWER_Z_INDEX, Drawer } from './Drawer';
export type { DrawerProps, UiDrawerProps } from './Drawer';

export {
  Button,
  Card,
  Collapse,
  Dropdown,
  Input,
  InputNumber,
  Select,
  Switch,
  Table,
  Tag,
} from 'antd';

// Tier 3: Transparent pass-through components and utilities.
export {
  Alert,
  App,
  AutoComplete,
  Badge,
  Checkbox,
  Col,
  ConfigProvider,
  DatePicker,
  Descriptions,
  Divider,
  Empty,
  Form,
  Image,
  List,
  Menu,
  Pagination,
  Popconfirm,
  Popover,
  Progress,
  Radio,
  Row,
  Slider,
  Space,
  Spin,
  Tabs,
  TimePicker,
  Typography,
  Upload,
  message,
  theme,
} from 'antd';

// Shared types.
export type {
  AutoCompleteProps,
  ButtonProps,
  CardProps,
  CollapseProps,
  DropdownProps,
  FormInstance,
  FormListFieldData,
  FormProps,
  InputNumberProps,
  InputProps,
  InputRef,
  MenuProps,
  PopconfirmProps,
  PopoverProps,
  RadioChangeEvent,
  SelectProps,
  SwitchProps,
  TableProps,
  TabsProps,
  TagProps,
  ThemeConfig,
  UploadProps,
} from 'antd';
export type {
  ColumnsType,
  ColumnType,
  TablePaginationConfig,
} from 'antd/es/table';
