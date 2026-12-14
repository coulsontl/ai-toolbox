/** Web shim for `@tauri-apps/plugin-shell` (minimal subset). */

export interface CommandEvents {
  close?: (payload: { code: number | null; signal: number | null }) => void;
  error?: (payload: string) => void;
  stdout?: (line: string) => void;
  stderr?: (line: string) => void;
}

export class Command {
  readonly program: string;
  readonly args: string[];

  constructor(program: string, args: string[] = []) {
    this.program = program;
    this.args = args;
  }

  static create(program: string, args: string[] = []): Command {
    return new Command(program, args);
  }

  spawn(): Promise<never> {
    return Promise.reject(new Error('Shell commands are not available in web mode'));
  }

  execute(): Promise<never> {
    return Promise.reject(new Error('Shell commands are not available in web mode'));
  }

  static sidecar(): Promise<never> {
    return Promise.reject(new Error('Shell commands are not available in web mode'));
  }
}

export const open = async (path: string): Promise<void> => {
  if (typeof window !== 'undefined') {
    window.open(path, '_blank', 'noopener,noreferrer');
  }
};

export const kill = async (_pid: number): Promise<void> => {};
