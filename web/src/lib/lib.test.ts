import { describe, expect, test } from 'vitest'
import { ApiError, RepeatKey, take } from '../api/client.ts'
import { en } from '../i18n/en.ts'
import { pickLanguage } from '../i18n/index.ts'
import { zh } from '../i18n/zh.ts'
import { localPath } from './back.ts'
import { isCode, suggestCode } from './code.ts'

test('a short code comes from the name', () => {
	const codes = {
		'Website launch': 'WL',
		Home: 'HOME',
		'Éclair 2 go': 'E2G',
		'2026 plan': 'PLAN',
		家庭: 'WORK',
		'': 'WORK',
	}
	for (const [name, code] of Object.entries(codes)) expect(suggestCode(name), name).toBe(code)
	expect(isCode(suggestCode('a b c d e f g h i j k l m'))).toBe(true)
})

test('a short code has 2 to 10 capital letters or digits after a letter', () => {
	expect(['AB', 'A234567890'].every(isCode)).toBe(true)
	expect(['A', '1A', 'ab', 'A2345678901', 'A-B', ''].some(isCode)).toBe(false)
})

test('someone who signs in returns only to a page of the board', () => {
	const at = (wanted?: string) => localPath(wanted, 'https://guild.test')
	expect(at('/w/wsp_1?tab=people#top')).toBe('/w/wsp_1?tab=people#top')
	for (const wanted of [
		undefined,
		'',
		'https://other.test/',
		'//other.test/',
		'/\\other.test',
		'javascript:alert(1)',
		'/auth/sign-in',
		'/sign-in',
	])
		expect(at(wanted), wanted).toBe('/')
})

test('the first known language of the browser is used until someone chooses', () => {
	expect(pickLanguage(null, ['fr-FR', 'zh-CN', 'en'])).toBe('zh')
	expect(pickLanguage(null, ['fr'])).toBe('en')
	expect(pickLanguage('en', ['zh'])).toBe('en')
	expect(pickLanguage('xx', ['zh'])).toBe('zh')
})

describe('a key for repeats', () => {
	test('stays while nobody knows whether the request arrived', () => {
		const key = new RepeatKey()
		const first = key.for({ name: 'a' })
		key.settle(new ApiError('offline'))
		expect(key.for({ name: 'a' })).toBe(first)
	})
	test('changes with the input, after a refusal and after success', () => {
		const key = new RepeatKey()
		const seen = new Set([key.for('a'), key.for('b')])
		key.settle(new ApiError('already_exists'))
		seen.add(key.for('b'))
		key.settle(null)
		seen.add(key.for('b'))
		expect(seen.size).toBe(4)
	})
})

test('an answer that is not from Guild counts as busy, and none as offline', async () => {
	const response = new Response('<html>', { status: 502 })
	await expect(take(Promise.resolve({ error: '<html>', response }))).rejects.toMatchObject({
		code: 'unavailable',
	})
	await expect(take(Promise.reject(new TypeError('fetch')))).rejects.toMatchObject({ code: 'offline' })
})

test('both languages have a text for everything', () => {
	const texts = (value: object): string[] =>
		Object.values(value).flatMap((item: unknown) =>
			typeof item === 'object' && item
				? texts(item)
				: [typeof item === 'function' ? String((item as (word: string) => unknown)('X')) : String(item)],
		)
	expect(texts(zh).every((text) => text.trim() !== '')).toBe(true)
	expect(texts(zh)).toHaveLength(texts(en).length)
	expect(texts(zh).join('')).not.toContain('undefined')
})
