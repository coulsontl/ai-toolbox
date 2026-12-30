import React from 'react';
import { Modal as AntdModal, type ModalProps } from 'antd';
import { CONFIG_PREVIEW_MODAL_WIDTH } from '@/components/common/configPreviewLayout';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import {
  shouldCloseOnKeepAliveDeactivate,
  useKeepAlive,
} from '@/components/layout/KeepAliveOutlet/context';

export type { ModalProps };

export type ModalPreset = 'form' | 'preview' | 'compact' | 'confirm';

export interface UiModalProps extends ModalProps {
  preset?: ModalPreset;
}

const MODAL_PRESET_WIDTH: Record<ModalPreset, string | number> = {
  form: STANDARD_FORM_MODAL_WIDTH,
  preview: CONFIG_PREVIEW_MODAL_WIDTH,
  compact: 520,
  confirm: 440,
};

type AntdModalStatics = Pick<
  typeof AntdModal,
  | 'confirm'
  | 'info'
  | 'success'
  | 'error'
  | 'warning'
  | 'warn'
  | 'useModal'
  | 'destroyAll'
  | 'config'
  | '_InternalPanelDoNotUseOrYouWillBeFired'
>;

const ModalComponent: React.FC<UiModalProps> = ({
  preset,
  centered = true,
  width,
  open,
  onCancel,
  ...rest
}) => {
  const { isActive } = useKeepAlive();
  const isOpen = Boolean(open);
  const previousStateRef = React.useRef({ isActive, open: isOpen });
  const onCancelRef = React.useRef(onCancel);
  onCancelRef.current = onCancel;

  React.useEffect(() => {
    const previousState = previousStateRef.current;
    if (
      shouldCloseOnKeepAliveDeactivate(previousState.isActive, isActive, previousState.open)
    ) {
      onCancelRef.current?.(undefined as unknown as React.MouseEvent<HTMLButtonElement>);
    }
    previousStateRef.current = { isActive, open: isOpen };
  }, [isActive, isOpen]);

  const resolvedWidth = width ?? (preset ? MODAL_PRESET_WIDTH[preset] : undefined);
  return (
    <AntdModal
      {...rest}
      open={isOpen && isActive}
      onCancel={onCancel}
      centered={centered}
      width={resolvedWidth}
    />
  );
};

ModalComponent.displayName = 'Modal';

export const Modal = Object.assign(ModalComponent, {
  confirm: AntdModal.confirm,
  info: AntdModal.info,
  success: AntdModal.success,
  error: AntdModal.error,
  warning: AntdModal.warning,
  warn: AntdModal.warn,
  useModal: AntdModal.useModal,
  destroyAll: AntdModal.destroyAll,
  config: AntdModal.config,
  _InternalPanelDoNotUseOrYouWillBeFired: AntdModal._InternalPanelDoNotUseOrYouWillBeFired,
} satisfies AntdModalStatics) as typeof ModalComponent & AntdModalStatics;
