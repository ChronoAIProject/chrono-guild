/** A page of this board, or its first page for anything else. */
export function localPath(wanted: string | undefined, origin: string): string {
	if (!wanted) return '/'
	const url = URL.parse(wanted, origin)
	if (url?.origin !== origin || url.pathname === '/sign-in' || url.pathname.startsWith('/auth/')) return '/'
	return url.pathname + url.search + url.hash
}
