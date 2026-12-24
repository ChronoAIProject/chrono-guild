import { randomBytes } from 'node:crypto'
import AxeBuilder from '@axe-core/playwright'
import { expect, test as base, type Page } from '@playwright/test'
import { BOARD, NYXID } from './places.ts'

export async function newToken(kind: 'token' | 'service', name: string): Promise<string> {
	const answer = await fetch(`${NYXID}/test/${kind}?${new URLSearchParams({ name })}`)
	return ((await answer.json()) as { token: string }).token
}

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
	async becomes(is: 'silent' | 'revoked' | 'operator' | 'normal') {
		await fetch(`${NYXID}/test/person?${new URLSearchParams({ name: this.name, is })}`)
	}

	/** A new access token, as a product gets it that this person signed in to. */
	token = () => newToken('token', this.name)

	/** Uses the API without the board. */
	async call<T>(method: string, path: string, body?: object, headers?: Record<string, string>): Promise<T> {
		const own = { authorization: `Bearer ${await this.token()}`, 'idempotency-key': crypto.randomUUID() }
		const all = { ...own, 'content-type': 'application/json', ...headers }
		const response = await fetch(BOARD + path, {
			method,
			headers: all,
			...(body && { body: JSON.stringify(body) }),
		})
		if (!response.ok) throw new Error(`${method} ${path}: ${await response.text()}`)
		return (response.status === 204 ? undefined : await response.json()) as T
	}

	/** Creates a workspace without the board. Returns its id. */
	async owns(name: string): Promise<string> {
		const body = { owner: { type: 'person', id: this.subject }, name, key_prefix: 'TEAM' }
		return (await this.call<{ id: string }>('POST', '/v1/workspaces', body)).id
	}
}

/** An organization in NyxID that no other test knows. */
export class Organization {
	readonly name: string
	readonly id: string

	constructor(first: string) {
		this.name = `${first} ${randomBytes(4).toString('hex')}`
		this.id = `org-${randomBytes(8).toString('hex')}`
	}

	/** Who is in it from now on, and as what. */
	async has(...people: [Person, 'admin' | 'member' | 'viewer'][]) {
		await (following ??= guildFollows())
		await this.tell(...people)
	}

	async tell(...people: [Person, 'admin' | 'member' | 'viewer'][]) {
		const roles = Object.fromEntries(people.map(([{ subject }, role]) => [subject, role]))
		const body = JSON.stringify({ id: this.id, name: this.name, roles })
		await fetch(`${NYXID}/test/organization`, { method: 'POST', body })
	}
}

let following: Promise<void> | undefined

/** Guild hears only a moment after its start that NyxID answers about organizations. Before, no admin counts. */
async function guildFollows() {
	const [ada, first] = [new Person('Ada'), new Organization('First')]
	await first.tell([ada, 'admin'])
	const body = { owner: { type: 'organization', id: first.id }, name: 'First', key_prefix: 'FIRST' }
	await expect(() => ada.call('POST', '/v1/workspaces', body)).toPass({ timeout: 20_000 })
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
