import { defineConfig } from 'vite';
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';

// HamUI and HamUI-Dashboard are consumed as ES-module source from their git
// dependencies (package.json pins the commits). Their package "main" points
// at dist/ builds that are not committed to git, so the bare imports are
// aliased to the sources, as HamUI-Dashboard does itself. HAMUI_DIR /
// HAMUI_DASHBOARD_DIR point at local checkouts instead (for developing
// against unpublished HamUI changes).
const dir = (env, pkg) => (process.env[env] ? resolve(process.env[env]) : resolve(__dirname, 'node_modules', pkg));
const hamui = dir('HAMUI_DIR', 'hamui');
const dashboard = dir('HAMUI_DASHBOARD_DIR', 'hamui-dashboard');
for (const [p, f] of [[hamui, 'src/js/index.js'], [hamui, 'src/js/media/index.js'], [hamui, 'src/css/hamui-core.css'], [dashboard, 'src/index.js']]) {
  if (!existsSync(resolve(p, f))) console.warn(`missing ${resolve(p, f)}: run npm install`);
}

// `npm run dev` proxies the API and the WebSocket to a plutosatd
// (default: plutosatd --sim on this machine, port 8080).
const target = process.env.PLUTOSATD ?? 'http://127.0.0.1:8080';

export default defineConfig({
  resolve: {
    alias: [
      { find: /^hamui$/, replacement: resolve(hamui, 'src/js/index.js') },
      { find: /^hamui\/media$/, replacement: resolve(hamui, 'src/js/media/index.js') },
      // HamUI's core stylesheet (its `hamui/css/core`: without the VideoPanel
      // and DecodeList styles) plus the VideoPanel styles; no DecodeList here
      { find: /^hamui\/css$/, replacement: resolve(hamui, 'src/css/hamui-core.css') },
      { find: /^hamui\/css\/video$/, replacement: resolve(hamui, 'src/css/ham/video.css') },
      { find: /^hamui-dashboard$/, replacement: resolve(dashboard, 'src/index.js') },
      { find: /^hamui-dashboard\/css$/, replacement: resolve(dashboard, 'src/css/dashboard.css') },
    ],
  },
  server: {
    host: process.env.HOST ?? '127.0.0.1',
    proxy: {
      '/api': { target, changeOrigin: true },
      '/ws': { target, ws: true, changeOrigin: true },
    },
  },
  preview: {
    proxy: {
      '/api': { target, changeOrigin: true },
      '/ws': { target, ws: true, changeOrigin: true },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: ['chrome107', 'safari16.4'],
    sourcemap: false,
    assetsInlineLimit: 0,
  },
});
