import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// The Tauri shell serves the production build and injects the CSP from tauri.conf.json.
// The dev server keeps a relaxed policy because React refresh injects inline scripts.
export default defineConfig({
  base: './',
  plugins: [react()],
  clearScreen: false,
  server: { port: 5174, strictPort: true, host: '127.0.0.1' },
  build: { outDir: 'dist', emptyOutDir: true, target: 'chrome130' },
});
