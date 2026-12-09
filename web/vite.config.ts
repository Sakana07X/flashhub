import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'

function readWorkspaceVersion(): string {
  try {
    const raw = readFileSync(resolve(import.meta.dirname, '../Cargo.toml'), 'utf-8')
    const section = raw.match(/\[workspace\.package\]([\s\S]*?)(?:\r?\n\[|$)/)?.[1]
    const match = section?.match(/^\s*version\s*=\s*"([^"]+)"/m)
    return match?.[1]?.trim() ?? ''
  } catch {
    return ''
  }
}

const webBuildVersion = readWorkspaceVersion()

export default defineConfig({
  plugins: [vue(), tailwindcss()],
  define: {
    __WEB_BUILD_VERSION__: JSON.stringify(webBuildVersion),
  },
  server: {
    port: 5199,
    proxy: {
      '/api': { target: 'http://127.0.0.1:18080', changeOrigin: true },
    },
  },
  build: { outDir: 'dist', emptyOutDir: true },
})
