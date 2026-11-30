import { defineConfig } from 'vite';

// The server embeds `dist/` into its binary. During UI development run
// `npm run dev` and start the server with
// `--public-url http://localhost:5173` so passkeys match the dev origin;
// API and WebSocket calls are proxied to it.
const backend = process.env.SHEPHERD_BACKEND ?? 'http://127.0.0.1:7700';

export default defineConfig({
  build: {
    target: 'es2022',
    sourcemap: false,
    chunkSizeWarningLimit: 600,
  },
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      '/api': { target: backend, ws: true, changeOrigin: false },
      '/join.sh': backend,
      '/dl': backend,
    },
  },
});
