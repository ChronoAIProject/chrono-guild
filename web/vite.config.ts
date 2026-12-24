import tailwind from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vitest/config'

const service = process.env['GUILD_DEV_URL'] ?? 'http://127.0.0.1:28402'

export default defineConfig({
	plugins: [react(), tailwind()],
	// The policy of the page allows no address that begins with `data:`.
	build: { assetsInlineLimit: 0, modulePreload: { polyfill: false }, license: { fileName: 'licenses.md' } },
	server: { port: 28405, strictPort: true, proxy: { '/v1': service, '/auth': service } },
	test: { include: ['src/**/*.test.ts'] },
})
