// A person makes a workspace on the board, and two products do work in it together. They are the programs in
// `crates/guild-examples`. The person approves in the product that they talk to, with their own sign-in.
import { spawn } from 'node:child_process'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer, type AddressInfo } from 'node:net'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { expect, expectGoodPage, newToken, Person, test } from './fixtures.ts'
import { BOARD } from './places.ts'

const programs = process.env['GUILD_BIN']
	? dirname(process.env['GUILD_BIN'])
	: join(import.meta.dirname, '../../target/debug')

async function freePort(): Promise<number> {
	const server = createServer()
	await new Promise<void>((ready) => server.listen(0, '127.0.0.1', ready))
	const { port } = server.address() as AddressInfo
	await new Promise((closed) => server.close(closed))
	return port
}

/** Registers a product for this person, connects it to the workspace and starts it. */
async function start(owner: Person, workspace: string, name: 'assistant' | 'hosted') {
	const account = `svc-${name}`
	const body = { name, principal: account, delivery: { type: 'stream' } }
	const { runtime } = await owner.call<{ runtime: { id: string } }>('POST', '/v1/runtimes', body)
	const scopes = { scopes: ['agents_manage', 'work_perform', 'work_create'] }
	await owner.call('PUT', `/v1/workspaces/${workspace}/runtimes/${runtime.id}`, scopes)
	const [port, folder] = [await freePort(), await mkdtemp(join(tmpdir(), `guild-${name}-`))]
	const places = ['--guild', BOARD, '--listen', `127.0.0.1:${port}`, '--folder', folder]
	const process_ = spawn(join(programs, name), [...places, '--runtime', runtime.id], {
		env: { ...process.env, GUILD_TOKEN: await newToken('service', account) },
		stdio: 'inherit',
	})
	const url = `http://127.0.0.1:${port}`
	await expect(async () => {
		expect((await fetch(`${url}/ready`)).ok).toBe(true)
	}).toPass({ timeout: 20_000 })
	const stop = async () => {
		process_.kill()
		await rm(folder, { recursive: true, force: true })
	}
	return { url, stop }
}

test('two products work together, and the person approves in one of them', async ({ page }, info) => {
	test.setTimeout(90_000)
	const ada = new Person('Ada')
	await page.goto('/new')
	await ada.signIn(page)
	await page.getByLabel('Name', { exact: true }).fill('Website launch')
	await page.getByRole('button', { name: 'Create workspace' }).click()
	await expect(page.getByRole('heading', { name: 'Website launch' })).toBeVisible()
	const workspace = new URL(page.url()).pathname.split('/')[2] ?? ''
	await info.attach('board', { body: await page.screenshot(), contentType: 'image/png' })

	const [assistant, hosted] = [
		await start(ada, workspace, 'assistant'),
		await start(ada, workspace, 'hosted'),
	]
	try {
		const token = await ada.token()
		const shared = await fetch(`${hosted.url}/shares`, {
			method: 'POST',
			headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
			body: JSON.stringify({ workspace_id: workspace }),
		})
		expect(shared.status).toBe(200)

		await page.goto(assistant.url)
		await expectGoodPage(page)
		await page.getByLabel('Access token').fill(token)
		await page.getByLabel('Workspace id').fill(workspace)
		await page.getByRole('button', { name: 'Share my assistant' }).click()
		await expect(page.getByRole('status')).toHaveText('Your assistant works there now.')
		await page.getByLabel('What do you need?').fill('A page for the launch')
		await page.getByRole('button', { name: 'Send' }).click()
		await expect(page.getByText('Builder works on it as WL-1.')).toBeVisible()

		const waits = page.getByRole('listitem').filter({ has: page.getByRole('button', { name: 'Approve' }) })
		await expect(waits).toContainText('Announcement: It is here at last: A page for the launch', {
			timeout: 30_000,
		})
		await expectGoodPage(page)
		await waits.getByLabel('What should change?').fill('Make it blue')
		await waits.getByRole('button', { name: 'Ask for changes' }).click()
		await expect(waits).toContainText('Changed after the review: Make it blue', { timeout: 30_000 })
		await info.attach('approval', {
			body: await page.screenshot({ fullPage: true }),
			contentType: 'image/png',
		})
		await waits.getByRole('button', { name: 'Approve' }).click()

		await expect(page.getByText('WL-1 is ready.')).toBeVisible()
		await expect(waits).toBeHidden()
		await info.attach('ready', { body: await page.screenshot({ fullPage: true }), contentType: 'image/png' })

		interface Work {
			items: { key: string; status: string; assignee: { id: string } }[]
		}
		const { items } = await ada.call<Work>('GET', `/v1/workspaces/${workspace}/work-items`)
		expect(items.map(({ key, status }) => [key, status]).sort()).toEqual([
			['WL-1', 'completed'],
			['WL-2', 'completed'],
		])
		expect(items[0]?.assignee.id).not.toBe(items[1]?.assignee.id)
	} finally {
		await Promise.all([assistant.stop(), hosted.stop()])
	}
})
