import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { getRouteApi, Link } from '@tanstack/react-router'
import { useId, useRef, useState, type ReactElement, type SubmitEvent } from 'react'
import {
	api,
	ApiError,
	RepeatKey,
	take,
	type Me,
	type Member,
	type Role,
	type Workspace as Shape,
} from '../api/client.ts'
import {
	invitationsQuery,
	membersQuery,
	meInQuery,
	sessionQuery,
	useShowWorkspace,
	workspaceQuery,
} from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { Button, mainLink } from '../ui/Button.tsx'
import { Field } from '../ui/Field.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'
import { Invitations } from './Invitations.tsx'

const route = getRouteApi('/shell/w/$workspaceId')
const section = 'grid gap-5 border-t border-line pt-8'

function Person({ member, me }: { member: Member; me: Me }) {
	const text = useText()
	const session = useQuery(sessionQuery)
	const self = member.subject === me.subject
	// Until someone gives a name, Guild has only the id.
	const unnamed = member.display_name === member.subject
	const name = (unnamed && self && session.data?.name) || member.display_name
	const role = member.active && (member.effective_role ?? member.role)
	return (
		<li className="grid gap-x-4 gap-y-0.5 px-4 py-3 sm:grid-cols-[1fr_auto]">
			<p className="min-w-0 font-medium wrap-anywhere">
				{name} {self && <span className="font-normal text-soft">({text.workspace.you})</span>}
			</p>
			<p className="text-sm sm:text-right">{role ? text.roles[role].name : text.workspace.former}</p>
			{role && <p className="text-sm text-soft sm:col-span-2">{text.roles[role].may}</p>}
		</li>
	)
}

function People({ workspace, me, role }: { workspace: Shape; me: Me; role: Role }) {
	const { id } = workspace
	const invites = workspace.state === 'active' && !workspace.stopped && (role === 'owner' || role === 'admin')
	const text = useText()
	const members = useInfiniteQuery(membersQuery(id))
	const all = members.data?.pages.flatMap((page) => page.items) ?? []
	const shown = all.toSorted((a, b) => Number(b.active) - Number(a.active))
	const alone = members.data && !members.hasNextPage && all.filter((member) => member.active).length === 1
	return (
		<section className={section} aria-labelledby="people">
			<div className="grid gap-1">
				<h2 id="people">{text.workspace.people}</h2>
				<p className="text-soft">
					{workspace.organization_access === 'members'
						? text.workspace.peopleOrganization
						: alone
							? text.workspace.alone
							: text.workspace.peopleHint}
				</p>
			</div>
			{members.isPending && <Loading />}
			{shown.length > 0 && (
				<ul className="divide-y divide-line rounded-xl border border-line bg-sheet">
					{shown.map((member) => (
						<Person key={member.id} member={member} me={me} />
					))}
				</ul>
			)}
			{members.error && (
				<Problem error={members.error} retry={members.data ? members.fetchNextPage : members.refetch} />
			)}
			{members.hasNextPage && !members.error && (
				<Button
					className="justify-self-start"
					disabled={members.isFetching}
					onClick={() => void members.fetchNextPage()}
				>
					{text.workspace.more}
				</Button>
			)}
			{invites && <Invitations id={id} role={role} members={all} />}
		</section>
	)
}

/** Changes a workspace that nobody else has changed since it was shown. */
function useChange(workspace: Shape) {
	const [key] = useState(() => new RepeatKey())
	const show = useShowWorkspace()
	const client = useQueryClient()
	return useMutation({
		mutationFn: (body: { name: string } | { state: 'active' | 'archived' }) => {
			const header = {
				'Idempotency-Key': key.for([workspace.revision, body]),
				'If-Match': `"${workspace.revision}"`,
			}
			const params = { path: { workspace_id: workspace.id }, header }
			return take(api.PATCH('/v1/workspaces/{workspace_id}', { params, body }))
		},
		onSettled: (_, error) => {
			key.settle(error)
		},
		onSuccess: async (changed) => {
			// Archiving ended all links.
			await client.invalidateQueries({ queryKey: invitationsQuery(workspace.id).queryKey })
			await show(changed)
		},
		onError: (error) => {
			if (error instanceof ApiError && ['revision_mismatch', 'invalid_state'].includes(error.code))
				return client.invalidateQueries({ queryKey: workspaceQuery(workspace.id).queryKey, exact: true })
			return undefined
		},
	})
}

function Rename({ workspace }: { workspace: Shape }) {
	const text = useText()
	const change = useChange(workspace)
	const [typed, setTyped] = useState<string>()
	const name = typed ?? workspace.name
	const clean = name.trim()
	const problem =
		clean === '' ? text.create.nameMissing : clean.length > 100 ? text.create.nameLong : undefined
	const outdated = change.error instanceof ApiError && change.error.code === 'revision_mismatch'
	const submit = (event: SubmitEvent) => {
		event.preventDefault()
		if (problem || clean === workspace.name) return
		change.mutate(
			{ name: clean },
			{
				onSuccess: () => {
					setTyped(undefined)
				},
			},
		)
	}
	return (
		<form noValidate onSubmit={submit} className="grid max-w-lg gap-3">
			<Field
				label={text.workspace.name}
				value={name}
				problem={problem}
				autoComplete="off"
				onChange={(event) => {
					setTyped(event.target.value)
					if (!change.isPending) change.reset()
				}}
			/>
			{outdated && (
				<p role="alert" className="rounded-lg bg-bad-sheet p-4">
					{text.workspace.changed}
				</p>
			)}
			{change.error && !outdated && <Problem error={change.error} />}
			<div className="flex items-center gap-4">
				<Button type="submit" disabled={change.isPending || Boolean(problem) || clean === workspace.name}>
					{change.isPending ? text.saving : text.save}
				</Button>
				<p role="status" className="text-soft">
					{change.isSuccess && typed === undefined ? text.saved : ''}
				</p>
			</div>
		</form>
	)
}

function Archive({ workspace }: { workspace: Shape }) {
	const text = useText()
	const change = useChange(workspace)
	const dialog = useRef<HTMLDialogElement>(null)
	const title = useId()
	if (workspace.state === 'archived')
		return (
			<div className="grid justify-items-start gap-3">
				<p className="text-soft">{text.workspace.restoreText}</p>
				{change.error && <Problem error={change.error} />}
				<Button
					disabled={change.isPending}
					onClick={() => {
						change.mutate({ state: 'active' })
					}}
				>
					{text.workspace.restore}
				</Button>
			</div>
		)
	return (
		<div className="grid justify-items-start gap-3">
			<p className="max-w-prose text-soft">{text.workspace.archiveText}</p>
			<Button
				onClick={() => {
					change.reset()
					dialog.current?.showModal()
				}}
			>
				{text.workspace.archive}
			</Button>
			<dialog
				ref={dialog}
				aria-labelledby={title}
				className="m-auto w-md max-w-[calc(100vw-2rem)] rounded-xl border border-line bg-sheet p-6 text-ink backdrop:bg-black/50"
			>
				<div className="grid gap-4">
					<h2 id={title} className="wrap-anywhere">
						{text.workspace.archiveAsk(workspace.name)}
					</h2>
					<p className="text-soft">{text.workspace.archiveText}</p>
					{change.error && <Problem error={change.error} />}
					<div className="flex flex-wrap gap-3">
						<Button
							look="main"
							disabled={change.isPending}
							onClick={() => {
								change.mutate(
									{ state: 'archived' },
									{ onSuccess: () => document.getElementById('content')?.focus() },
								)
							}}
						>
							{text.workspace.archive}
						</Button>
						<Button onClick={() => dialog.current?.close()}>{text.cancel}</Button>
					</div>
				</div>
			</dialog>
		</div>
	)
}

function Settings({ workspace, role }: { workspace: Shape; role: Role }) {
	const text = useText()
	if ((role !== 'owner' && role !== 'admin') || workspace.stopped) return null
	const archived = workspace.state === 'archived'
	// The only change that an archived workspace takes is to use it again, and archiving is for owners.
	if (archived && role !== 'owner') return null
	return (
		<section className={section} aria-labelledby="settings">
			<h2 id="settings">{text.workspace.settings}</h2>
			{!archived && <Rename workspace={workspace} />}
			{role === 'owner' && <Archive workspace={workspace} />}
		</section>
	)
}

function Missing() {
	const text = useText()
	useTitle(text.workspace.missing)
	return (
		<div className="grid justify-items-start gap-6">
			<h1>{text.workspace.missing}</h1>
			<p className="max-w-prose text-soft">{text.workspace.missingText}</p>
			<Link to="/" className={mainLink}>
				{text.notFound.home}
			</Link>
		</div>
	)
}

function Open({ workspace, me }: { workspace: Shape; me: Me }) {
	const text = useText()
	useTitle(workspace.name)
	const role = me.memberships.find((membership) => membership.workspace_id === workspace.id)?.role ?? 'viewer'
	const created = new Date(workspace.created_at).toLocaleDateString(text.locale, { dateStyle: 'long' })
	return (
		<div className="grid gap-10">
			<div className="grid gap-3">
				<Link to="/" className="justify-self-start py-2 text-sm text-soft hover:text-ink">
					<span aria-hidden="true">← </span>
					{text.workspace.back}
				</Link>
				<h1 className="wrap-anywhere">{workspace.name}</h1>
				<p className="flex flex-wrap gap-x-5 gap-y-1 text-sm text-soft">
					<span>
						{text.workspace.code} <span className="font-mono text-ink">{workspace.key_prefix}</span>
					</span>
					<span>{text.roles[role].name}</span>
					<span>{text.workspace.created(created)}</span>
				</p>
				{workspace.state === 'archived' && (
					<p className="rounded-lg bg-sunk p-4">
						<strong className="font-semibold">{text.workspace.archived}.</strong>{' '}
						{text.workspace.archivedText}
					</p>
				)}
				{workspace.stopped && (
					<p className="wrap-anywhere rounded-lg bg-sunk p-4">
						<strong className="font-semibold">{text.workspace.stopped}.</strong> {text.workspace.stoppedText}{' '}
						{text.workspace.stoppedReason(workspace.stopped.reason)}
					</p>
				)}
			</div>
			<People workspace={workspace} me={me} role={role} />
			<Settings workspace={workspace} role={role} />
		</div>
	)
}

export function Workspace(): ReactElement {
	const { workspaceId } = route.useParams()
	const workspace = useQuery(workspaceQuery(workspaceId))
	const me = useQuery({ ...meInQuery(workspaceId), enabled: workspace.isSuccess })
	if (workspace.error instanceof ApiError && workspace.error.code === 'not_found') return <Missing />
	if (workspace.data && me.data) return <Open key={workspaceId} workspace={workspace.data} me={me.data} />
	const failed = [workspace, me].find((query) => query.error)
	if (!failed) return <Loading />
	return <Problem error={failed.error} retry={failed.refetch} />
}
