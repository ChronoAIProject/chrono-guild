import { useQuery } from '@tanstack/react-query'
import { getRouteApi, useRouter } from '@tanstack/react-router'
import { useEffect, type ReactElement } from 'react'
import { sessionQuery } from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { localPath } from '../lib/back.ts'
import { mainLink } from '../ui/Button.tsx'
import { LanguageChoice, ThemeChoice } from '../ui/Preferences.tsx'
import { Mark } from '../ui/Shell.tsx'

const route = getRouteApi('/sign-in')

export function SignIn(): ReactElement {
	const text = useText()
	useTitle(text.signIn.title)
	const search = route.useSearch()
	const router = useRouter()
	const back = localPath(search.return_to, window.location.origin)
	const { data: session } = useQuery(sessionQuery)
	useEffect(() => {
		// Another tab may have signed in already.
		if (session) router.history.replace(back)
	}, [session, router, back])
	return (
		<main className="mx-auto grid min-h-dvh max-w-md content-center gap-8 px-4 py-10">
			<div className="grid gap-4">
				<p className="flex items-center gap-2.5 font-semibold">
					<Mark />
					{text.app}
				</p>
				<h1>{text.signIn.title}</h1>
				<p className="text-soft">{text.signIn.intro}</p>
			</div>
			{search.problem && (
				<p
					role="alert"
					className={`rounded-lg p-4 ${search.problem === 'canceled' ? 'bg-sunk' : 'bg-bad-sheet'}`}
				>
					{text.signIn.problems[search.problem]}
				</p>
			)}
			<div className="grid gap-3">
				<a href={`/auth/sign-in?${new URLSearchParams({ return_to: back })}`} className={mainLink}>
					{text.signIn.button}
				</a>
				<p className="text-sm text-soft">{text.signIn.hint}</p>
			</div>
			<div className="grid grid-cols-2 gap-4 border-t border-line pt-6">
				<LanguageChoice />
				<ThemeChoice />
			</div>
		</main>
	)
}
