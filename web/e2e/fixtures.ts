import { randomBytes } from 'node:crypto'
import AxeBuilder from '@axe-core/playwright'
import { expect, test as base, type Page } from '@playwright/test'
import { BOARD, NYXID } from './places.ts'

/** Someone whom no other test knows. */
export class Person {
	readonly name: string
	readonly subject: string

	constructor(first: string) {
		this.name = `${first}-${randomBytes(4).toString('hex')}`
		this.subject = this.name.toLowerCase()
	}

	/** Presses the button on the sign-in page and gives this name at NyxID. */
	async signIn(page: Page) {
		await page.getByRole('link', { name: /NyxID/ }).click()
		await page.getByLabel('Your name').fill(this.name)
		await page.getByRole('button', { name: 'Continue' }).click()
		await page.waitForURL(`${BOARD}/**`)
	}

	/** What NyxID does about this person from now on. */
	async becomes(is: 'silent' | 'revoked' | 'normal') {
		await fetch(`${NYXID}/test/person?${new URLSearchParams({ name: this.name, is })}`)
	}

	/** Uses the API without the board. */
	async call<T>(method: string, path: string, body?: object, headers?: Record<string, string>): Promise<T> {
		const answer = await fetch(`${NYXID}/test/token?${new URLSearchParams({ name: this.name })}`)
		const { token } = (await answer.json()) as { token: string }
		const own = { authorization: `Bearer ${token}`, 'idempotency-key': crypto.randomUUID() }
		const all = { ...own, 'content-type': 'application/json', ...headers }
		const response = await fetch(BOARD + path, {
			method,
			headers: all,
			...(body && { body: JSON.stringify(body) }),
		})
		if (!response.ok) throw new Error(`${method} ${path}: ${await response.text()}`)
		return (await response.json()) as T
	}

	/** Creates a workspace without the board. Returns its id. */
	async owns(name: string): Promise<string> {
		const body = { owner: { type: 'person', id: this.subject }, name, key_prefix: 'TEAM' }
		return (await this.call<{ id: string }>('POST', '/v1/workspaces', body)).id
	}
}

export const test = base.extend<{ quiet: undefined }>({
	// The browser reports a blocked script or style, and a fault of the board, only on its console.
	quiet: [
		async ({ page }, provide) => {
			const said: string[] = []
			page.on('pageerror', (error) => said.push(error.message))
			page.on('console', (message) => {
				// Every refused request is an error to the browser.
				if (message.type() === 'error' && !message.text().startsWith('Failed to load resource'))
					said.push(message.text())
			})
			await provide(undefined)
			expect(said).toEqual([])
		},
		{ auto: true },
	],
})

/** Everyone can read and use what is on the page, and nothing sticks out at the side. */
export async function expectGoodPage(page: Page) {
	const { violations } = await new AxeBuilder({ page }).analyze()
	expect(violations.map(({ id, nodes }) => [id, nodes.map((node) => node.html)])).toEqual([])
	const width = await page.evaluate(() => [document.documentElement.scrollWidth, window.innerWidth] as const)
	expect(width[0]).toBeLessThanOrEqual(width[1])
}

export { expect }
