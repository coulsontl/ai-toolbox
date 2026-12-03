import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'path';

const host = process.env.TAURI_DEV_HOST;

// https://vite.dev/config/
export default defineConfig(() => ({
  plugins: [
    react(),
  ],

  resolve: {
    alias: {
      "@": path.resolve(__dirname, "./web"),
    },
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
