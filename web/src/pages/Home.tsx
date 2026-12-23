import { useQuery } from '@tanstack/react-query'
import type { ReactElement } from 'react'
import { Link } from '@tanstack/react-router'
import type { Membership } from '../api/client.ts'
import { meQuery } from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { mainLink } from '../ui/Button.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'

function Workspaces({ memberships }: { memberships: Membership[] }) {
	const text = useText()
	const sorted = memberships.toSorted((a, b) => a.workspace_name.localeCompare(b.workspace_name, text.locale))
	return (
		<ul className="divide-y divide-line overflow-hidden rounded-xl border border-line bg-sheet">
			{sorted.map((membership) => (
				<li key={membership.workspace_id}>
					<Link
						to="/w/$workspaceId"
						params={{ workspaceId: membership.workspace_id }}
						className="flex min-h-16 items-center justify-between gap-4 px-4 py-3 -outline-offset-2 hover:bg-sunk"
					>
						<span className="min-w-0 font-medium wrap-anywhere">{membership.workspace_name}</span>
						<span className="shrink-0 text-sm text-soft">{text.roles[membership.role].name}</span>
					</Link>
				</li>
			))}
		</ul>
	)
}

export function Home(): ReactElement {
	const text = useText()
	useTitle(text.home.title)
	const me = useQuery(meQuery)
	const some = me.data && me.data.memberships.length > 0
	return (
		<div className="grid gap-6">
			<div className="flex flex-wrap items-center justify-between gap-4">
				<h1>{me.data && !some ? text.home.empty : text.home.title}</h1>
				{some && (
					<Link to="/new" className={mainLink}>
						{text.home.create}
					</Link>
				)}
			</div>
			{me.isPending && <Loading />}
			{me.error && <Problem error={me.error} retry={me.refetch} />}
			{me.data && some && <Workspaces memberships={me.data.memberships} />}
			{me.data && !some && (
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
