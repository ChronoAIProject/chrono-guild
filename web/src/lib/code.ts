const FALLBACK = 'WORK'

export const isCode = (code: string) => /^[A-Z][A-Z0-9]{1,9}$/.test(code)

/** A short code for a workspace of this name: the initials of several words, or the start of one. */
export function suggestCode(name: string): string {
	const plain = name
		.normalize('NFD')
		.replace(/\p{M}/gu, '')
		.toUpperCase()
		.replace(/^[^A-Z]+/, '')
	const words = plain.match(/[A-Z0-9]+/g) ?? []
	const [first = ''] = words
	const code = words.length > 1 ? words.map((word) => word.charAt(0)).join('') : first.slice(0, 4)
	return isCode(code.slice(0, 10)) ? code.slice(0, 10) : FALLBACK
}
