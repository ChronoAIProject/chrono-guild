// Starts a real Guild that serves the built board, and a stand-in for NyxID. With `--dev` people open the
// development server of Vite instead. MongoDB and Valkey must run: see `compose.yaml`.
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import { createServer } from 'vite'
import { CLIENT, GUILD, OPERATOR, PRODUCTS, startNyxId } from './nyxid.ts'
import { BOARD, NYXID } from './places.ts'

const root = join(import.meta.dirname, '../..')
const dev = process.argv.includes('--dev')
const issuer = 'https://nyxid.test'

const nyxid = startNyxId(NYXID, issuer)
const settings = {
	GUILD_LISTEN: '127.0.0.1:28402',
	GUILD_METRICS_LISTEN: '127.0.0.1:28403',
	GUILD_MONGODB_URL: `mongodb://127.0.0.1:${process.env['GUILD_TEST_MONGODB_PORT'] ?? '28200'}/?replicaSet=guild`,
	GUILD_MONGODB_DATABASE: 'board_browser_tests',
	GUILD_VALKEY_URL: `rediss://localhost:${process.env['GUILD_TEST_VALKEY_PORT'] ?? '28201'}`,
	GUILD_VALKEY_USER: 'guild',
	GUILD_VALKEY_PASSWORD: 'development',
	GUILD_VALKEY_CA: join(root, 'target/dev-tls/ca.crt'),
	GUILD_ENVIRONMENT: 'board-browser-tests',
	GUILD_MASTER_KEYS: `1:${Buffer.alloc(32, 7).toString('base64')}`,
	GUILD_NYXID_URL: NYXID,
	GUILD_NYXID_ISSUER: issuer,
	GUILD_NYXID_SERVICE_ID: 'svc-guild',
	GUILD_NYXID_ASSERTION_AUDIENCE: 'https://guild.test',
	GUILD_NYXID_CLIENT_ID: GUILD.id,
	GUILD_NYXID_CLIENT_SECRET: GUILD.secret,
	GUILD_NYXID_CLIENTS: CLIENT,
	GUILD_NYXID_PEOPLE_CLIENTS: CLIENT,
	GUILD_NYXID_SERVICE_ACCOUNTS: PRODUCTS.join(),
	GUILD_NYXID_OPERATOR_ROLE: OPERATOR,
	GUILD_BOARD_URL: dev ? 'http://localhost:28405' : BOARD,
	GUILD_BOARD_CLIENT_ID: CLIENT,
	GUILD_BOARD_FILES: join(import.meta.dirname, '../dist'),
}
const program = process.env['GUILD_BIN'] ?? join(root, 'target/debug/guild')
const guild = spawn(program, ['serve'], { env: { ...process.env, ...settings }, stdio: 'inherit' })
guild.on('error', (error) => {
	console.error(`${program} does not start. Build it with: cargo build -p guild-service`, error.message)
	process.exit(1)
})
guild.on('exit', (code) => process.exit(code ?? 1))
for (const signal of ['SIGINT', 'SIGTERM'] as const)
	process.on(signal, () => {
		nyxid.close()
		guild.kill('SIGTERM')
	})

if (dev) {
	const vite = await createServer({ root: join(import.meta.dirname, '..') })
	await vite.listen()
	vite.printUrls()
}
