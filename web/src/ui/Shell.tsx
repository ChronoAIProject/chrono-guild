import { useMutation, useQuery } from '@tanstack/react-query'
import { Link, Outlet, useRouter, useRouterState } from '@tanstack/react-router'
import { useEffect, useRef, type ReactElement } from 'react'
import { board } from '../api/client.ts'
import { sessionQuery } from '../api/queries.ts'
import { useText } from '../i18n/index.ts'
import { Button } from './Button.tsx'
import { LanguageChoice, ThemeChoice } from './Preferences.tsx'
import { Loading, Problem } from './Problem.tsx'

export function Mark() {
	return <img src="/favicon.svg" alt="" width="28" height="28" />
}

function Account({ name }: { name: string | null }) {
	const text = useText()
	const signOut = useMutation({
		mutationFn: () => board('/auth/sign-out', 'POST'),
		// A new page, so that nothing that this person saw stays in memory.
		onSuccess: () => {
			window.location.assign('/sign-in')
		},
	})
	const shown = name ?? text.account.unnamed
	return (
		<>
			<button
				type="button"
				popoverTarget="account"
				aria-label={text.account.open(shown)}
				className="flex min-h-11 max-w-48 min-w-0 items-center gap-2 rounded-lg px-3 hover:bg-sunk"
			>
				<span className="truncate">{shown}</span>
				<svg viewBox="0 0 12 8" className="w-3 shrink-0" aria-hidden="true">
					<path d="m1 1 5 5 5-5" fill="none" stroke="currentColor" strokeWidth="1.8" />
				</svg>
			</button>
			<div
				id="account"
				popover="auto"
				className="fixed inset-auto top-15 right-[max(0.75rem,calc(50vw-23rem))] m-0 w-72 max-w-[calc(100vw-1.5rem)] rounded-xl border border-line bg-sheet p-4 text-ink shadow-lg"
			>
				<div className="grid gap-4">
					<LanguageChoice />
					<ThemeChoice />
					<div className="grid gap-2 border-t border-line pt-4">
						<Button
							disabled={signOut.isPending}
							onClick={() => {
								signOut.mutate()
							}}
						>
							{text.account.signOut}
						</Button>
						<p className="text-sm text-soft">{text.account.signOutHint}</p>
						{signOut.error && <Problem error={signOut.error} />}
					</div>
				</div>
			</div>
		</>
	)
}

/** Everything that needs someone who is signed in. */
export function Shell(): ReactElement {
	const text = useText()
	const session = useQuery(sessionQuery)
	const router = useRouter()
	const signedOut = session.data === null
	useEffect(() => {
		if (!signedOut) return
		const search = { return_to: router.state.location.href }
		void router.navigate({ to: '/sign-in', search, replace: true })
	}, [signedOut, router])
	const path = useRouterState({ select: (state) => state.location.pathname })
	const shown = useRef(path)
	useEffect(() => {
		// A screen reader then reads the new page, and Tab goes on from its start.
		if (shown.current !== path) document.getElementById('content')?.focus()
		shown.current = path
	}, [path])
	if (signedOut) return <></>
	return (
		<>
			<a
				href="#content"
				className="sr-only focus:not-sr-only focus:absolute focus:z-10 focus:bg-sheet focus:p-3"
			>
				{text.skip}
			</a>
			<header className="border-b border-line bg-sheet">
				<div className="mx-auto flex h-14 max-w-3xl items-center justify-between gap-4 px-4">
					<Link to="/" className="flex min-h-11 items-center gap-2.5 font-semibold whitespace-nowrap">
						<Mark />
						{text.app}
					</Link>
					{session.data && <Account name={session.data.name} />}
				</div>
			</header>
			<main id="content" tabIndex={-1} className="mx-auto max-w-3xl px-4 py-8 outline-none sm:py-12">
				{session.data && <Outlet />}
				{session.isPending && <Loading />}
				{session.error && !session.data && <Problem error={session.error} retry={session.refetch} />}
			</main>
		</>
	)
}
