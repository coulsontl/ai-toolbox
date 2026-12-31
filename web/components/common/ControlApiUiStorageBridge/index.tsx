import React from 'react';
import { listen } from '@tauri-apps/api/event';
import {
  CONTROL_API_UI_STORAGE_REQUEST_EVENT,
  resolveControlApiUiStorage,
  type ControlApiUiStorageRequest,
} from '@/services';
import {
  UI_STORAGE_CHANGED_EVENT,
  executeUiStorageRequest,
} from './executeUiStorageRequest';

/**
 * Headless bridge for Control API `ui-storage` requests.
 *
 * Mounted once under the app providers next to `ControlApiApprovalModal`. It
 * executes the requested `localStorage` operation on the page, replies to the
 * backend so the parked CLI call unblocks, and broadcasts mutations on the
 * `UI_STORAGE_CHANGED_EVENT` window event so live views can resync without a
 * reload.
 */
export const ControlApiUiStorageBridge: React.FC = () => {
  React.useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;

    listen<ControlApiUiStorageRequest>(CONTROL_API_UI_STORAGE_REQUEST_EVENT, (event) => {
      const request = event.payload;
      let storage: Storage | null = null;
      try {
        storage = window.localStorage;
      } catch {
        storage = null;
      }
      const { reply, changed } = executeUiStorageRequest(request, storage);
      if (changed) {
        window.dispatchEvent(
          new CustomEvent(UI_STORAGE_CHANGED_EVENT, { detail: changed }),
        );
      }
      void resolveControlApiUiStorage(request.requestId, reply).catch(() => {});
    })
      .then((dispose) => {
        if (disposed) {
          dispose();
        } else {
          unlisten = dispose;
        }
      })
      .catch((error) => {
        console.error('Failed to listen for control API ui storage requests:', error);
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  return null;
};

export default ControlApiUiStorageBridge;
