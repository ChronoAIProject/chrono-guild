/** What an invitation link holds. Whoever has it can join, so it is treated like a password. */
export interface InvitationLink {
	workspace: string
	invitation: string
	token: string
}

export const INVITE = '/invite'
const PLACE = 'guild.invitation'
/** Where the browser allows no storage, the link lasts until the page closes. */
let held: string | null = null

/** The part after `#` never leaves the browser: not to Guild, not into a log, not to another site. */
export const linkTo = (link: InvitationLink, origin: string) =>
	`${origin}${INVITE}#${link.workspace}.${link.invitation}.${link.token}`

export function readLink(text: string): InvitationLink | undefined {
	const [, workspace, invitation, token] =
		/^(wsp_[0-9a-z]{26})\.(inv_[0-9a-z]{26})\.([\w-]{43})$/.exec(text) ?? []
	return workspace && invitation && token ? { workspace, invitation, token } : undefined
}

export const opened = {
	/**
	 * Moves the link out of the address and into this tab, where it outlasts a sign-in. The router must not see
	 * the address before that, because it repeats it in others. Returns whether there was one.
	 */
	take: (): boolean => {
		const text = window.location.hash.slice(1)
		if (window.location.pathname !== INVITE || text === '') return false
		held = text
		try {
			sessionStorage.setItem(PLACE, text)
		} catch {
			// Storage is off.
		}
		window.history.replaceState(null, '', INVITE)
		return true
	},
	read: (): string | null => {
		try {
			return sessionStorage.getItem(PLACE) ?? held
		} catch {
			return held
		}
	},
	forget: () => {
		held = null
		try {
			sessionStorage.removeItem(PLACE)
		} catch {
			// Storage is off.
		}
	},
}
