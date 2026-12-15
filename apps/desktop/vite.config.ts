import { defineConfig } from "vite";

// Settings follow the Tauri 2 guide for Vite (https://v2.tauri.app/start/frontend/vite/).
export default defineConfig({
  // Keep Rust compiler messages visible when running `pnpm tauri dev`.
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  envPrefix: ["VITE_", "TAURI_ENV_"],
  build: {
    // WebView2 on Windows is Chromium based and evergreen.
    target: "chrome120",
    outDir: "dist",
    emptyOutDir: true,
    // Keep the shared mapping library in a separate, locally packaged asset.
    // Text and layout changes then leave its content hash untouched.
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [{ name: "maplibre", test: /[\\/]node_modules[\\/]maplibre-gl[\\/].*\.m?js$/ }],
        },
      },
    },
    // MapLibre GL JS is about 1 MB minified and is loaded from disk.
    chunkSizeWarningLimit: 1200,
  },
});
