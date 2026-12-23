import { useQuery } from '@tanstack/react-query'
import type { ReactElement } from 'react'
import { Link } from '@tanstack/react-router'
import type { MyOrganization, WorkspacePlace } from '../api/client.ts'
import { placesQuery } from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { mainLink } from '../ui/Button.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'

interface Props {
	places: WorkspacePlace[]
	organizations: MyOrganization[]
}

function Workspaces({ places, organizations }: Props) {
	const text = useText()
	const sorted = places.toSorted((a, b) => a.name.localeCompare(b.name, text.locale))
	const names = new Map(organizations.map(({ id, name }) => [id, name]))
	return (
		<ul className="divide-y divide-line overflow-hidden rounded-xl border border-line bg-sheet">
			{sorted.map((place) => (
				<li key={place.id}>
					<Link
						to="/w/$workspaceId"
						params={{ workspaceId: place.id }}
						className="flex min-h-16 items-center justify-between gap-4 px-4 py-3 -outline-offset-2 hover:bg-sunk"
					>
						<span className="grid min-w-0 gap-0.5 wrap-anywhere">
							<span className="font-medium">{place.name}</span>
							{place.owner.type === 'organization' && (
								<span className="text-sm text-soft">
									{names.get(place.owner.id) ?? text.home.organization}
								</span>
							)}
						</span>
						<span className="grid shrink-0 gap-0.5 text-right text-sm text-soft">
							<span>{text.roles[place.role].name}</span>
							{!place.entered && <span>{text.home.open}</span>}
						</span>
					</Link>
				</li>
			))}
		</ul>
	)
}

export function Home(): ReactElement {
	const text = useText()
	useTitle(text.home.title)
	const mine = useQuery(placesQuery)
	const some = mine.data && mine.data.workspaces.length > 0
	return (
		<div className="grid gap-6">
			<div className="flex flex-wrap items-center justify-between gap-4">
				<h1>{mine.data && !some ? text.home.empty : text.home.title}</h1>
				{some && (
					<Link to="/new" className={mainLink}>
						{text.home.create}
					</Link>
				)}
			</div>
			{mine.isPending && <Loading />}
			{mine.error && <Problem error={mine.error} retry={mine.refetch} />}
			{mine.data && some && (
				<Workspaces places={mine.data.workspaces} organizations={mine.data.organizations ?? []} />
			)}
			{mine.data && !some && (
				<div className="grid justify-items-start gap-6">
					<p className="max-w-prose text-soft">{text.home.emptyText}</p>
					<Link to="/new" className={mainLink}>
						{text.home.emptyCreate}
					</Link>
				</div>
			)}
		</div>
	)
}
