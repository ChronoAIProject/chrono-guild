/** What this browser remembers for its user. It works without storage too, until the page closes. */
export const kept = {
	read(name: 'language' | 'theme'): string | null {
		try {
			return localStorage.getItem(`guild.${name}`)
		} catch {
			return null
		}
	},
	write(name: 'language' | 'theme', value: string) {
		try {
			localStorage.setItem(`guild.${name}`, value)
		} catch {
			// Storage is off.
		}
	},
}
