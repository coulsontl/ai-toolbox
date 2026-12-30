import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'path';

const host = process.env.TAURI_DEV_HOST;
const isWebRuntime = process.env.VITE_RUNTIME === 'web';

const webShimAliases = isWebRuntime
  ? [
      { find: '@tauri-apps/api/core', replacement: path.resolve(__dirname, './web/platform/web-shim/core.ts') },
      { find: '@tauri-apps/api/event', replacement: path.resolve(__dirname, './web/platform/web-shim/event.ts') },
      { find: '@tauri-apps/api/app', replacement: path.resolve(__dirname, './web/platform/web-shim/app.ts') },
      { find: '@tauri-apps/plugin-opener', replacement: path.resolve(__dirname, './web/platform/web-shim/opener.ts') },
      { find: '@tauri-apps/plugin-dialog', replacement: path.resolve(__dirname, './web/platform/web-shim/dialog.ts') },
      { find: '@tauri-apps/plugin-os', replacement: path.resolve(__dirname, './web/platform/web-shim/os.ts') },
      { find: '@tauri-apps/plugin-fs', replacement: path.resolve(__dirname, './web/platform/web-shim/fs.ts') },
      { find: '@tauri-apps/plugin-shell', replacement: path.resolve(__dirname, './web/platform/web-shim/shell.ts') },
    ]
  : [];

// https://vite.dev/config/
export default defineConfig(() => ({
  // The headless web build is served under `/web/`; desktop Tauri keeps `/`.
  base: isWebRuntime ? '/web/' : '/',

  plugins: [
    react(),
  ],

  define: {
    __AI_TOOLBOX_WEB_RUNTIME__: JSON.stringify(isWebRuntime),
  },

  resolve: {
    alias: [
      { find: '@', replacement: path.resolve(__dirname, './web') },
      ...webShimAliases,
    ],
  },

  css: {
    preprocessorOptions: {
      less: {
        javascriptEnabled: true,
      },
    },
  },

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 5173,
    strictPort: true,
    host: host || "127.0.0.1",
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 5174,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `tauri` and agent-only repo docs
      ignored: [
        "**/tauri/**",
        "**/AGENTS.md",
        "**/module-agents-template.md",
        // Agent config/state and scratch build directories are gitignored; on
        // Windows junctions or locked cargo build-script binaries make chokidar
        // fail with EBUSY/EPERM and abort dev.
        "**/.claude/**",
        "**/.agents/**",
        "**/.tmp/**",
      ],
    },
  },
}));
