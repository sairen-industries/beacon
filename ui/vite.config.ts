/// <reference types="vitest/config" />
import { defineConfig } from "vite";

export default defineConfig({
  build: { outDir: "dist", emptyOutDir: true, assetsInlineLimit: 0 },
  server: { proxy: { "/api": "http://localhost:8080" } },
  // Vitest blanks every CSS import unless told otherwise, `?raw` included.
  // The contrast test reads tokens.css and style.css as text, so those
  // files are let through.
  // src/test-hashchange.ts holds back happy-dom's timer-driven hashchange
  // in every test, so a navigation lands only when a test delivers it.
  test: { css: { include: [/tokens\.css/, /style\.css/] }, setupFiles: ["src/test-hashchange.ts"] },
});
