import { defineConfig, devices } from '@playwright/test'
import { BOARD } from './e2e/places.ts'

const ci = Boolean(process.env['CI'])

export default defineConfig({
	testDir: 'e2e',
	fullyParallel: true,
	forbidOnly: ci,
	workers: ci ? 2 : 3,
	reporter: ci ? [['github'], ['list']] : 'list',
	expect: { timeout: 15_000 },
	use: { baseURL: BOARD, trace: 'retain-on-failure', locale: 'en-GB' },
	projects: [
		{ name: 'computer', use: { ...devices['Desktop Chrome'] } },
		{ name: 'phone', use: { ...devices['Pixel 7'] } },
	],
	webServer: { command: 'node e2e/stack.ts', url: `${BOARD}/readyz`, timeout: 60_000 },
})
