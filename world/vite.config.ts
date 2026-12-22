import { defineConfig } from "vite";

export default defineConfig({
  base: "/",
  build: {
    target: "es2023",
    // The server only allows files, so nothing may be inlined as a data: URL.
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    chunkSizeWarningLimit: 900,
  },
});
