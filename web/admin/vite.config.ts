import { readFileSync } from 'node:fs'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

export default defineConfig({
  base: '/admin/',
  plugins: [
    react(),
    {
      name: 'auth-styles',
      generateBundle() {
        // The password and device pages need the design system before admin access.
        for (const [fileName, asset] of [
          ['auth/design.css', 'index.css'],
          ['auth/fonts/Manrope.woff2', 'font/manrope.woff2'],
        ]) {
          const path = import.meta.resolve(`@cofob2/design-system-css/${asset}`)
          this.emitFile({ type: 'asset', fileName, source: readFileSync(new URL(path)) })
        }
      },
    },
  ],
  server: {
    proxy: {
      '/api': 'http://127.0.0.1:8080',
      '/auth': 'http://127.0.0.1:8080',
    },
  },
})
