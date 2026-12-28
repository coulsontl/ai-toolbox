import React from 'react';
import { Spin } from '@/ui';
import { RouterProvider } from 'react-router-dom';
import { emit } from '@tauri-apps/api/event';
import { router } from './routes';
import { Providers } from './providers';
import { getStartupRecoveryInfo, type StartupRecoveryKind } from '@/services';
import { PanelAuthGate } from '@/features/auth';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import RecoveryApp from './RecoveryApp';

type RecoveryState =
  | { status: 'loading' }
  | { status: 'recovery'; kind: StartupRecoveryKind; message: string }
  | { status: 'normal' };

function App() {
  const webRuntime = isWebRuntime();
  const [state, setState] = React.useState<RecoveryState>(() =>
    webRuntime ? { status: 'normal' } : { status: 'loading' },
  );

  React.useEffect(() => {
    const sendReady = () => {
      emit('frontend-ready').catch(() => {});
    };
    sendReady();
    const timer = window.setTimeout(sendReady, 1000);
    return () => window.clearTimeout(timer);
  }, []);

  React.useEffect(() => {
    if (webRuntime) return;
    let cancelled = false;
    getStartupRecoveryInfo()
      .then((info) => {
        if (cancelled) return;
        setState(
          info
            ? { status: 'recovery', kind: info.kind, message: info.message }
            : { status: 'normal' },
        );
      })
      .catch((error) => {
        // If the recovery command itself is unavailable, fall back to the
        // normal boot path (which will surface any real DB error its own way).
        console.error('Failed to query startup recovery state:', error);
        if (!cancelled) setState({ status: 'normal' });
      });
    return () => {
      cancelled = true;
    };
  }, [webRuntime]);

  if (state.status === 'loading') {
    return (
      <div
        style={{
          display: 'flex',
          justifyContent: 'center',
          alignItems: 'center',
          minHeight: '100vh',
        }}
      >
        <Spin size="large" />
      </div>
    );
  }

  if (state.status === 'recovery') {
    return <RecoveryApp kind={state.kind} errorMessage={state.message} />;
  }

  return (
    <PanelAuthGate>
      <Providers>
        <RouterProvider router={router} />
      </Providers>
    </PanelAuthGate>
  );
}

export default App;
