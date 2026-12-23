// Runs before the first paint, so that a page never flashes in the other theme.
try {
	const theme = localStorage.getItem('guild.theme')
	if (theme === 'light' || theme === 'dark') document.documentElement.dataset.theme = theme
} catch {
	// Storage is off. The theme of the device counts.
}
