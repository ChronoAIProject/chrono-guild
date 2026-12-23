import { createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { INVITE, opened } from './lib/invitation.ts'
import { Crash, NotFound } from './pages/Fallbacks.tsx'
import { Home } from './pages/Home.tsx'
import { Join } from './pages/Join.tsx'
import { NewWorkspace } from './pages/NewWorkspace.tsx'
import { SignIn } from './pages/SignIn.tsx'
import { Workspace } from './pages/Workspace.tsx'
import { Shell } from './ui/Shell.tsx'

const problems = ['canceled', 'expired', 'refused', 'unavailable'] as const

const root = createRootRoute({ errorComponent: Crash })

const signIn = createRoute({
	getParentRoute: () => root,
	path: '/sign-in',
	component: SignIn,
	validateSearch: (search: Record<string, unknown>) => {
		const problem = problems.find((known) => known === search['problem'])
		const back = search['return_to']
		return { ...(problem && { problem }), ...(typeof back === 'string' && { return_to: back }) }
	},
})

const shell = createRoute({ getParentRoute: () => root, id: 'shell', component: Shell })
const home = createRoute({ getParentRoute: () => shell, path: '/', component: Home })
const create = createRoute({ getParentRoute: () => shell, path: '/new', component: NewWorkspace })
const workspace = createRoute({ getParentRoute: () => shell, path: '/w/$workspaceId', component: Workspace })
const join = createRoute({ getParentRoute: () => shell, path: INVITE, component: Join })
const missing = createRoute({ getParentRoute: () => shell, path: '$', component: NotFound })

const routes = root.addChildren([signIn, shell.addChildren([home, create, workspace, join, missing])])

opened.take()
// Someone put another link into the address of this open page.
window.addEventListener('hashchange', () => {
	if (opened.take()) window.location.reload()
})

export const router = createRouter({ routeTree: routes, scrollRestoration: true })

declare module '@tanstack/react-router' {
	interface Register {
		router: typeof router
	}
}
