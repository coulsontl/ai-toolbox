/**
 * Load the proxy profile pool for channel/account/login proxy selectors.
 *
 * The Settings page manages the full snapshot (including test URL); this hook
 * only needs the profile list and exposes loading/failure flags so callers
 * can share one fetch across a drawer and its child selectors.
 */

import React from 'react';
import { listProxyProfiles, type ProxyProfile } from '@/services/proxyPoolApi';

export interface UseProxyProfilesResult {
  profiles: ProxyProfile[];
  loading: boolean;
  /** True once the first request has settled (successfully or not). */
  loaded: boolean;
  loadFailed: boolean;
  reload: () => Promise<void>;
}

export function useProxyProfiles(enabled = true): UseProxyProfilesResult {
  const [profiles, setProfiles] = React.useState<ProxyProfile[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [loaded, setLoaded] = React.useState(false);
  const [loadFailed, setLoadFailed] = React.useState(false);
  const requestSeqRef = React.useRef(0);

  const reload = React.useCallback(async () => {
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;
    setLoading(true);
    try {
      const snapshot = await listProxyProfiles();
      if (seq !== requestSeqRef.current) {
        return;
      }
      setProfiles(Array.isArray(snapshot?.profiles) ? snapshot.profiles : []);
      setLoadFailed(false);
      setLoaded(true);
    } catch (error) {
      if (seq !== requestSeqRef.current) {
        return;
      }
      console.error('Failed to load proxy profiles:', error);
      setLoadFailed(true);
      setLoaded(true);
    } finally {
      if (seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  React.useEffect(() => {
    if (!enabled) {
      return;
    }
    void reload();
  }, [enabled, reload]);

  return { profiles, loading, loaded, loadFailed, reload };
}
