import React from 'react';
import { App, Checkbox } from '@/ui';
import { useSettingsStore } from '@/stores';

type AppModal = ReturnType<typeof App.useApp>['modal'];

interface DesktopAppRestartConfirmContentProps {
  description: React.ReactNode;
  checkboxLabel?: string;
  onDontAskAgainChange: (checked: boolean) => void;
}

const DesktopAppRestartConfirmContent: React.FC<
  DesktopAppRestartConfirmContentProps
> = ({ description, checkboxLabel, onDontAskAgainChange }) => {
  const [dontAskAgain, setDontAskAgain] = React.useState(false);
  return (
    <div>
      <div style={{ marginBottom: checkboxLabel ? 12 : 0 }}>{description}</div>
      {checkboxLabel ? (
        <Checkbox
          checked={dontAskAgain}
          onChange={(event) => {
            const checked = event.target.checked;
            setDontAskAgain(checked);
            onDontAskAgainChange(checked);
          }}
        >
          {checkboxLabel}
        </Checkbox>
      ) : null}
    </div>
  );
};

export interface DesktopAppRestartConfirmOptions {
  modal: AppModal;
  title: React.ReactNode;
  description: React.ReactNode;
  okText: React.ReactNode;
  cancelText: React.ReactNode;
  /** Whether the dialog offers the "don't ask again" checkbox. */
  includeDontAskAgain: boolean;
  dontAskAgainLabel: string;
  onConfirm: () => Promise<void> | void;
  onCancel?: () => void;
}

/**
 * Shared restart confirmation dialog. When the checkbox is ticked and the user
 * confirms, `confirm_before_desktop_app_restart` is persisted as `false`; the
 * general settings switch can turn it back on at any time.
 */
export const openDesktopAppRestartConfirm = ({
  modal,
  title,
  description,
  okText,
  cancelText,
  includeDontAskAgain,
  dontAskAgainLabel,
  onConfirm,
  onCancel,
}: DesktopAppRestartConfirmOptions) => {
  const dontAskAgainRef = { value: false };
  const content = includeDontAskAgain ? (
    <DesktopAppRestartConfirmContent
      description={description}
      checkboxLabel={dontAskAgainLabel}
      onDontAskAgainChange={(checked) => {
        dontAskAgainRef.value = checked;
      }}
    />
  ) : (
    <DesktopAppRestartConfirmContent
      description={description}
      onDontAskAgainChange={() => undefined}
    />
  );

  modal.confirm({
    title,
    content,
    okText,
    cancelText,
    onOk: async () => {
      if (includeDontAskAgain && dontAskAgainRef.value) {
        try {
          await useSettingsStore
            .getState()
            .setConfirmBeforeDesktopAppRestart(false);
        } catch (error) {
          console.error(
            'Failed to persist desktop app restart confirmation preference:',
            error,
          );
        }
      }
      await onConfirm();
    },
    onCancel: () => {
      onCancel?.();
    },
  });
};
