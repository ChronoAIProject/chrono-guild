import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useId, useState, type SubmitEvent } from 'react'
import {
	api,
	ApiError,
	RepeatKey,
	take,
	type Invitation,
	type Member,
	type NewInvitation,
	type Role,
} from '../api/client.ts'
import { invitationsQuery } from '../api/queries.ts'
import { useText, type Messages } from '../i18n/index.ts'
import { linkTo } from '../lib/invitation.ts'
import { Button } from '../ui/Button.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'
import { Select } from '../ui/Select.tsx'

export const shortDate = (time: string, text: Messages) =>
	new Date(time).toLocaleString(text.locale, { dateStyle: 'medium', timeStyle: 'short' })

function Fresh({ made, workspace }: { made: NewInvitation; workspace: string }) {
	const text = useText()
	const id = useId()
	const [copied, setCopied] = useState<boolean>()
	const { invitation, token } = made
	const link = linkTo({ workspace, invitation: invitation.id, token }, window.location.origin)
	const copy = async () => {
		try {
			await navigator.clipboard.writeText(link)
			setCopied(true)
		} catch {
			setCopied(false)
			const field = document.getElementById(id)
			if (field instanceof HTMLInputElement) field.select()
		}
	}
	return (
		<div className="grid gap-3 rounded-lg bg-sunk p-4">
			<label htmlFor={id} className="font-medium">
				{text.invite.link(text.roles[invitation.role].name)}
			</label>
			<div className="flex flex-wrap gap-3">
				<input
					id={id}
					readOnly
					value={link}
					aria-describedby={`${id}-hint`}
					onFocus={(event) => {
						event.target.select()
					}}
					className="min-h-11 min-w-0 flex-1 basis-60 rounded-lg border border-edge bg-sheet px-3 font-mono text-sm"
				/>
				<Button look="main" onClick={() => void copy()}>
					{text.invite.copy}
				</Button>
			</div>
			<p role="status" className={copied === undefined ? 'sr-only' : ''}>
				{copied === undefined ? text.invite.made : copied ? text.invite.copied : text.invite.copyYourself}
			</p>
			<p id={`${id}-hint`} className="text-sm text-soft">
				{text.invite.once(shortDate(invitation.expires_at, text))}
			</p>
		</div>
	)
}

interface OpenLinkProps {
	workspace: string
	invitation: Invitation
	maker: string | undefined
	onEnd: () => void
}

function OpenLink({ workspace, invitation, maker, onEnd }: OpenLinkProps) {
	const text = useText()
	const client = useQueryClient()
	const revoke = useMutation({
		mutationFn: () => {
			const path = { workspace_id: workspace, invitation_id: invitation.id }
			return take(
				api.DELETE('/v1/workspaces/{workspace_id}/invitations/{invitation_id}', { params: { path } }),
			)
		},
		onSuccess: async () => {
			onEnd()
			await client.invalidateQueries({ queryKey: invitationsQuery(workspace).queryKey })
			document.getElementById('invitations')?.focus()
		},
	})
	const role = text.roles[invitation.role].name
	const until = shortDate(invitation.expires_at, text)
	return (
		<li className="grid gap-3 px-4 py-3">
			<div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
				<div className="min-w-0">
					<p className="font-medium">{role}</p>
					<p className="text-sm wrap-anywhere text-soft">
						{maker ? text.invite.by(maker, until) : text.invite.until(until)}
					</p>
				</div>
				<Button
					aria-label={text.invite.revokeThis(role, until)}
					disabled={revoke.isPending}
					onClick={() => {
						revoke.mutate()
					}}
				>
					{text.invite.revoke}
				</Button>
			</div>
			{revoke.error && <Problem error={revoke.error} />}
		</li>
	)
}

/** For people who may invite others: makes links, and shows and revokes the open ones. */
export function Invitations({ id, role, members }: { id: string; role: Role; members: Member[] }) {
	const text = useText()
	const client = useQueryClient()
	const open = useQuery(invitationsQuery(id))
	const [key] = useState(() => new RepeatKey())
	const [offered, setOffered] = useState<Role>('member')
	const [made, setMade] = useState<NewInvitation>()
	const create = useMutation({
		mutationFn: (body: { role: Role }) => {
			const params = { path: { workspace_id: id }, header: { 'Idempotency-Key': key.for(body) } }
			return take(api.POST('/v1/workspaces/{workspace_id}/invitations', { params, body }))
		},
		onSettled: (_, error) => {
			key.settle(error)
		},
		onSuccess: (answer) => {
			setMade(answer)
			return client.invalidateQueries({ queryKey: invitationsQuery(id).queryKey })
		},
	})
	const full = create.error instanceof ApiError && create.error.code === 'invalid_state'
	const choices: Role[] = role === 'owner' ? ['admin', 'member', 'viewer'] : ['member', 'viewer']
	const submit = (event: SubmitEvent) => {
		event.preventDefault()
		create.mutate({ role: offered })
	}
	const names = new Map(members.map((member) => [member.id, member.display_name]))
	return (
		<div className="grid gap-5">
			<form onSubmit={submit} className="grid max-w-lg gap-4">
				<div className="grid gap-1">
					<h3 className="font-semibold">{text.invite.title}</h3>
					<p className="text-soft">{text.invite.intro}</p>
				</div>
				<Select
					label={text.invite.role}
					hint={text.roles[offered].may}
					value={offered}
					onChange={(event) => {
						setOffered(event.target.value as Role)
						if (create.isError) create.reset()
					}}
				>
					{choices.map((choice) => (
						<option key={choice} value={choice}>
							{text.roles[choice].name}
						</option>
					))}
				</Select>
				{full && (
					<p role="alert" className="rounded-lg bg-bad-sheet p-4">
						{text.invite.full}
					</p>
				)}
				{create.error && !full && <Problem error={create.error} />}
				<Button type="submit" className="justify-self-start" disabled={create.isPending}>
					{create.isPending ? text.invite.making : text.invite.make}
				</Button>
			</form>
			{made && <Fresh key={made.token} made={made} workspace={id} />}
			<div className="grid gap-3">
				<h3 id="invitations" tabIndex={-1} className="font-semibold outline-none">
					{text.invite.open}
				</h3>
				{open.isPending && <Loading />}
				{open.error && <Problem error={open.error} retry={open.refetch} />}
				{open.data?.items.length === 0 && <p className="text-soft">{text.invite.none}</p>}
				{open.data && open.data.items.length > 0 && (
					<ul className="divide-y divide-line rounded-xl border border-line bg-sheet">
						{open.data.items.map((invitation) => (
							<OpenLink
								key={invitation.id}
								workspace={id}
								invitation={invitation}
								maker={names.get(invitation.created_by)}
								onEnd={() => {
									setMade((now) => (now?.invitation.id === invitation.id ? undefined : now))
								}}
							/>
						))}
					</ul>
				)}
			</div>
		</div>
	)
}
