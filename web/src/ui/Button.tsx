import type { ComponentProps } from 'react'

const base =
	'inline-flex min-h-11 items-center justify-center rounded-lg px-4 py-2 text-center font-medium transition-colors'
const looks = {
	main: `${base} bg-accent text-on-accent enabled:hover:bg-accent/90`,
	plain: `${base} border border-edge bg-sheet text-ink enabled:hover:bg-sunk`,
}

/** For a link that is the main thing to do on a page. */
export const mainLink = `${base} bg-accent text-on-accent hover:bg-accent/90`

export function Button({
	look = 'plain',
	className = '',
	...rest
}: ComponentProps<'button'> & { look?: keyof typeof looks }) {
	return <button type="button" {...rest} className={`${looks[look]} ${className}`} />
}
