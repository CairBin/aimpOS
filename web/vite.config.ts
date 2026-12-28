import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { viteSingleFile } from 'vite-plugin-singlefile';
import path from 'node:path';
import fs from 'node:fs';

export default defineConfig({
  plugins: [
    react(),
    tailwindcss(),
    viteSingleFile(),
    {
      name: 'copy-to-aimp-kernel-assets',
      closeBundle() {
        const src = path.resolve(__dirname, 'dist/index.html');
        const dst = path.resolve(__dirname, '../crates/aimp-kernel/assets/dashboard.html');
        if (fs.existsSync(src)) {
          fs.copyFileSync(src, dst);
          console.log(`[aimp-web] synced singlefile bundle -> ${dst}`);
        }
      },
    },
  ],
  server: {
    port: 5173,
    proxy: {
      '/api': 'http://127.0.0.1:7070',
      '/ws': {
        target: 'ws://127.0.0.1:7070',
        ws: true,
      },
    },
  },
  build: {
    target: 'es2022',
    assetsInlineLimit: 100000000,
    cssCodeSplit: false,
    outDir: 'dist',
    emptyOutDir: true,
  },
});
