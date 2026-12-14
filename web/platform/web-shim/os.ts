/** Web shim for `@tauri-apps/plugin-os`. */
import {
  getCachedRuntimeCapabilities,
  normalizeRuntimeArch,
  normalizeRuntimeOs,
} from '../runtimeCapabilities';

type Platform = 'macos' | 'ios' | 'android' | 'windows' | 'linux' | 'freebsd' | 'dragonfly' | 'netbsd' | 'openbsd' | 'solaris' | 'illumos' | string;
type Architecture = 'x86' | 'x86_64' | 'arm' | 'aarch64' | 'mips' | 'mips64' | 'powerpc' | 'powerpc64' | 'riscv64' | 's390x' | 'sparc64' | string;
type OsType = 'linux' | 'windows' | 'macos' | 'ios' | 'android' | string;

const cachedOs = (): string => {
  const caps = getCachedRuntimeCapabilities();
  if (caps.os && caps.os !== 'unknown') {
    return normalizeRuntimeOs(caps.os);
  }
  if (typeof navigator !== 'undefined') {
    const ua = (navigator.userAgent || '').toLowerCase();
    if (ua.includes('windows')) return 'windows';
    if (ua.includes('mac')) return 'macos';
    return 'linux';
  }
  return 'linux';
};

export const platform = (): Platform => cachedOs();

export const type = (): OsType => {
  const os = cachedOs();
  if (os === 'macos' || os === 'ios' || os === 'android' || os === 'windows' || os === 'linux') {
    return os;
  }
  return 'linux';
};

export const arch = (): Architecture => {
  const caps = getCachedRuntimeCapabilities();
  if (caps.arch && caps.arch !== 'unknown') {
    return normalizeRuntimeArch(caps.arch);
  }
  if (typeof navigator !== 'undefined') {
    const ua = (navigator.userAgent || '').toLowerCase();
    if (ua.includes('arm64') || ua.includes('aarch64')) return 'aarch64';
    return 'x86_64';
  }
  return 'x86_64';
};

export const locale = async (): Promise<string | null> => {
  if (typeof navigator !== 'undefined' && navigator.language) {
    return navigator.language;
  }
  return null;
};

export const version = (): string => '';
export const family = (): string => type() === 'windows' ? 'windows' : type() === 'linux' ? 'unix' : type() === 'macos' || type() === 'ios' ? 'unix' : 'unix';
export const eol = (): string => type() === 'windows' ? '\r\n' : '\n';
export const exeExtension = (): string => type() === 'windows' ? 'exe' : '';
export const hostname = (): string =>
  typeof window !== 'undefined' ? window.location.hostname : '';
