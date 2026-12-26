import type { Page } from '@playwright/test'
import { expect, expectGoodPage, Person, test } from './fixtures.ts'
import { BOARD } from './places.ts'

interface Made {
	invitation: { id: string }
	token: string
}

/** Makes a link without the board. */
async function invite(maker: Person, workspace: string, role: string): Promise<string> {
	const made = await maker.call<Made>('POST', `/v1/workspaces/${workspace}/invitations`, { role })
	return `/invite#${workspace}.${made.invitation.id}.${made.token}`
}

const token = (link: string) => link.slice(link.lastIndexOf('.') + 1)
const gone = (page: Page) => page.getByRole('heading', { name: 'This link doesn’t work any more' })

test('someone with 50 open links reads that one has to go first', async ({ page }) => {
	const ada = new Person('Ada')
	const id = await ada.owns('Garden')
	await Promise.all(Array.from({ length: 50 }, () => invite(ada, id, 'viewer')))
	await page.goto(`/w/${id}`)
	await ada.signIn(page)
	await page.getByRole('button', { name: 'Make a link' }).click()
	await expect(page.getByRole('alert')).toContainText('No more links are possible right now.')
})

test('an owner makes a link, and someone new joins with it', async ({ page, browser }) => {
	const [ada, ben] = [new Person('Ada'), new Person('Ben')]
	const id = await ada.owns('Garden')
	await page.goto(`/w/${id}`)
	await ada.signIn(page)
	await expect(page.getByText('No link is open.')).toBeVisible()
	await page.getByLabel('Role').selectOption('Viewer')
	await page.getByRole('button', { name: 'Make a link' }).click()
	const field = page.getByLabel('Invitation link (Viewer)')
	await expect(field).toHaveValue(new RegExp(`^${BOARD}/invite#wsp_`))
	await expect(page.getByRole('button', { name: /^Revoke the link for Viewer/ })).toBeVisible()
	await expect(page.getByText(`Made by ${ada.name}`)).toBeVisible()
	await expectGoodPage(page)
	const link = await field.inputValue()

	const context = await browser.newContext({ baseURL: BOARD })
	const other = await context.newPage()
	// Everything that the browser sends, with the address that it says it comes from.
	const sent: string[] = []
	other.on('request', (request) => {
		if (!request.url().endsWith('/preview') && !request.url().endsWith('/accept'))
			sent.push(request.url(), JSON.stringify(request.headers()), request.postData() ?? '')
		else sent.push(request.url(), JSON.stringify(request.headers()))
	})
	await other.goto(link)
	await expect(other.getByRole('heading', { name: 'Sign in' })).toBeVisible()
	expect(other.url()).not.toContain(token(link))
	await ben.signIn(other)
	await expect(other.getByRole('heading', { name: 'Garden' })).toBeVisible()
	await expect(other.getByText('Can read everything')).toBeVisible()
	await expect(other.getByRole('definition').filter({ hasText: ben.name })).toBeVisible()
	await expectGoodPage(other)
	await other.getByRole('button', { name: 'Join workspace' }).click()
	await expect(other).toHaveURL(`${BOARD}/w/${id}`)
	await expect(other.getByRole('listitem').filter({ hasText: `${ben.name} (you)` })).toContainText('Viewer')
	await expect(other.getByRole('heading', { name: 'Invite someone' })).toBeHidden()
	expect(sent.length).toBeGreaterThan(10)
	expect(sent.filter((text) => text.includes(token(link)))).toEqual([])
	expect(await other.evaluate(() => JSON.stringify([sessionStorage, localStorage]))).not.toContain(
		token(link),
	)

	await other.goto(link)
	await expect(gone(other)).toBeVisible()
	await expectGoodPage(other)
	await context.close()

	await page.reload()
	await expect(page.getByText('No link is open.')).toBeVisible()
	await expect(page.getByRole('listitem').filter({ hasText: ben.name })).toBeVisible()
})

test('an admin offers less than an owner and revokes a link', async ({ page }) => {
	const [ada, ben] = [new Person('Ada'), new Person('Ben')]
	const id = await ada.owns('Garden')
	const role = { role: 'admin', display_name: ben.name }
	await ada.call('PUT', `/v1/workspaces/${id}/members/${ben.subject}`, role)
	await page.goto(`/w/${id}`)
	await ben.signIn(page)
	await expect(page.getByLabel('Role').getByRole('option')).toHaveText(['Member', 'Viewer'])
	await page.getByRole('button', { name: 'Make a link' }).click()
	const field = page.getByLabel('Invitation link (Member)')
	const link = await field.inputValue()
	await page.getByRole('button', { name: /^Revoke the link for Member/ }).click()
	await expect(page.getByText('No link is open.')).toBeVisible()
	await expect(field).toBeHidden()
	await expect(page.getByRole('heading', { name: 'Open links' })).toBeFocused()

	// Someone who is here learns no more about it than anyone else.
	await page.goto(link)
	await expect(gone(page)).toBeVisible()
	await page.goto(`${link}x`)
	await expect(gone(page)).toBeVisible()
	await page.getByRole('link', { name: 'Go to your workspaces' }).click()
	await expect(page.getByRole('link', { name: /Garden/ })).toBeVisible()
	await page.goto('/invite')
	await expect(page.getByRole('heading', { name: 'Open your invitation link again' })).toBeVisible()
	await expectGoodPage(page)
})

test('someone can leave an invitation open, and nobody joins twice', async ({ page }) => {
	const [ada, ben] = [new Person('Ada'), new Person('Ben')]
	const id = await ada.owns('Garden')
	const links = [await invite(ada, id, 'member'), await invite(ada, id, 'admin')] as const
	await page.goto(links[0])
	await ben.signIn(page)
	await page.getByRole('button', { name: 'Not now' }).click()
	await expect(page.getByRole('heading', { name: 'You’re not in a workspace yet' })).toBeVisible()
	await page.goto(links[0])
	await page.getByRole('button', { name: 'Join workspace' }).click()
	await expect(page.getByRole('listitem').filter({ hasText: `${ben.name} (you)` })).toContainText('Member')

	await page.goto(links[1])
	await expect(page.getByRole('heading', { name: 'You’re already in “Garden”' })).toBeVisible()
	await expectGoodPage(page)
	await page.getByRole('link', { name: 'Open the workspace' }).click()
	await expect(page.getByRole('listitem').filter({ hasText: `${ben.name} (you)` })).toContainText('Member')
})

test('joining works after a lost answer, and a second link replaces the first', async ({ page, context }) => {
	const [ada, ben] = [new Person('Ada'), new Person('Ben')]
	const [garden, kitchen] = [await ada.owns('Garden'), await new Person('Eve').owns('Kitchen')]
	const link = await invite(ada, garden, 'member')
	await page.goto(`/invite#${kitchen}.inv_x.wrong`)
	await ben.signIn(page)
	await expect(gone(page)).toBeVisible()
	// The address of the open page changes only after the #, so the browser loads nothing by itself.
	await page.evaluate((next) => {
		window.location.href = next
	}, link)
	await expect(page.getByRole('heading', { name: 'Garden' })).toBeVisible()
	expect(page.url()).toBe(`${BOARD}/invite`)

	await context.route('**/accept', async (route) => {
		await route.fetch()
		await route.abort()
	})
	await page.getByRole('button', { name: 'Join workspace' }).click()
	await expect(page.getByRole('alert')).toContainText('Guild can’t be reached')
	await context.unroute('**/accept')
	await page.getByRole('button', { name: 'Join workspace' }).click()
	await expect(page).toHaveURL(`${BOARD}/w/${garden}`)
	await expect(page.getByRole('main').getByRole('listitem')).toHaveCount(2)
})

test('an archived workspace invites nobody', async ({ page }) => {
	const ada = new Person('Ada')
	const id = await ada.owns('Garden')
	const link = await invite(ada, id, 'member')
	await page.goto(`/w/${id}`)
	await ada.signIn(page)
	await expect(page.getByRole('heading', { name: 'Invite someone' })).toBeVisible()
	await page.getByRole('button', { name: 'Archive this workspace' }).click()
	await page.getByRole('dialog').getByRole('button', { name: 'Archive this workspace' }).click()
	await expect(page.getByText('This workspace takes no new work.')).toBeVisible()
	await expect(page.getByRole('heading', { name: 'Invite someone' })).toBeHidden()
	await page.getByRole('button', { name: 'Use this workspace again' }).click()
	await expect(page.getByText('No link is open.')).toBeVisible()
	await page.goto(link)
	await expect(gone(page)).toBeVisible()
})

test.describe('in Chinese and dark', () => {
	test.use({ locale: 'zh-CN', colorScheme: 'dark' })
	test('inviting and joining are complete', async ({ page }) => {
		const [ada, ben] = [new Person('Ada'), new Person('Ben')]
		const id = await ada.owns('花园')
		const link = await invite(ada, id, 'member')
		await page.goto(`/w/${id}`)
		await ada.signIn(page)
		await page.getByRole('button', { name: '创建链接' }).click()
		await expect(page.getByLabel('邀请链接（成员）')).toBeVisible()
		await expectGoodPage(page)
		await page.context().clearCookies()
		await page.goto(link)
		await ben.signIn(page)
		await expect(page.getByRole('heading', { name: '花园' })).toBeVisible()
		await expectGoodPage(page)
		await page.getByRole('button', { name: '加入工作区' }).click()
		await expect(page.getByRole('listitem').filter({ hasText: ben.name })).toContainText('成员')
	})
})
