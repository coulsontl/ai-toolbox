/**
 * Proxy pool API service.
 *
 * Named proxy profiles plus per-channel/per-account proxy overrides live in
 * the backend database. Profiles are addressed by id; `ProxySelection` is the
 * shared shape stored on custom channels, plugin providers and plugin
 * accounts.
 */

import { invoke } from '@tauri-apps/api/core';

export type ProxyProtocol = 'http' | 'https' | 'socks5';

export interface ProxyTestResult {
  ok: boolean;
  latencyMs?: number | null;
  error?: string | null;
  testedAt: string;
}

export interface ProxyProfile {
  id: string;
  name: string;
  protocol: ProxyProtocol;
  host: string;
  port: number;
  username?: string | null;
  password?: string | null;
  enabled: boolean;
  lastTest?: ProxyTestResult | null;
  createdAt: string;
  updatedAt: string;
}

export interface ProxyPoolSnapshot {
  profiles: ProxyProfile[];
  testUrl: string;
  defaultTestUrl: string;
}

export interface SaveProxyProfileInput {
  id?: string | null;
  name: string;
  protocol: ProxyProtocol;
  host: string;
  port: number;
  username?: string | null;
  password?: string | null;
  enabled?: boolean;
}

export type ProxySelectionMode = 'inherit' | 'system' | 'direct' | 'profile';

export interface ProxySelection {
  mode: ProxySelectionMode;
  proxyId?: string | null;
}

/** Places that currently point at one proxy profile (global, channel or account labels). */
export type ProxyProfileReferences = string[];

export const listProxyProfiles = (): Promise<ProxyPoolSnapshot> =>
  invoke<ProxyPoolSnapshot>('list_proxy_profiles');

export const saveProxyProfile = (input: SaveProxyProfileInput): Promise<ProxyProfile> =>
  invoke<ProxyProfile>('save_proxy_profile', { input });

export const deleteProxyProfile = (id: string): Promise<ProxyPoolSnapshot> =>
  invoke<ProxyPoolSnapshot>('delete_proxy_profile', { id });

export const toggleProxyProfile = (id: string, enabled: boolean): Promise<ProxyProfile> =>
  invoke<ProxyProfile>('toggle_proxy_profile', { id, enabled });

/** Runs a connectivity test; the backend returns the updated profile with `lastTest`. */
export const testProxyProfile = (id: string): Promise<ProxyProfile> =>
  invoke<ProxyProfile>('test_proxy_profile', { id });

export const testProxyDraft = (input: SaveProxyProfileInput): Promise<ProxyTestResult> =>
  invoke<ProxyTestResult>('test_proxy_draft', { input });

export const saveProxyTestUrl = (testUrl: string): Promise<string> =>
  invoke<string>('save_proxy_test_url', { testUrl });

export const getProxyProfileReferences = (id: string): Promise<ProxyProfileReferences> =>
  invoke<ProxyProfileReferences>('get_proxy_profile_references', { id });
