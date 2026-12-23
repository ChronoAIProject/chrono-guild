import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { useState, type ReactElement } from 'react'
import { api, ApiError, RepeatKey, take, type InvitationPreview } from '../api/client.ts'
import { meQuery, previewQuery, sessionQuery, workspaceQuery } from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { opened, readLink, type InvitationLink } from '../lib/invitation.ts'
import { Button, mainLink } from '../ui/Button.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'
import { shortDate } from './Invitations.tsx'

function Dead({ title, why }: { title: string; why: string }) {
	const text = useText()
	useTitle(title)
	return (
		<div className="grid justify-items-start gap-6">
			<h1>{title}</h1>
			<p className="max-w-prose text-soft">{why}</p>
			<Link to="/" className={mainLink} onClick={opened.forget}>
				{text.notFound.home}
			</Link>
		</div>
	)
}

function Here({ link, preview }: { link: InvitationLink; preview: InvitationPreview }) {
	const text = useText()
	useTitle(text.join.here)
	return (
		<div className="grid justify-items-start gap-6">
			<h1 className="wrap-anywhere">{text.join.hereIn(preview.workspace_name)}</h1>
			<p className="max-w-prose text-soft">{text.join.hereText}</p>
			<Link
				to="/w/$workspaceId"
				params={{ workspaceId: link.workspace }}
				className={mainLink}
				onClick={opened.forget}
			>
				{text.join.enter}
			</Link>
		</div>
	)
}

function Confirm({ link, preview }: { link: InvitationLink; preview: InvitationPreview }) {
	const text = useText()
	useTitle(text.join.title)
	const client = useQueryClient()
	const navigate = useNavigate()
	const session = useQuery(sessionQuery)
	const [key] = useState(() => new RepeatKey())
	const accept = useMutation({
		mutationFn: () => {
			const params = {
				path: { workspace_id: link.workspace, invitation_id: link.invitation },
				header: { 'Idempotency-Key': key.for(link.invitation) },
			}
			const body = { token: link.token }
			return take(
				api.POST('/v1/workspaces/{workspace_id}/invitations/{invitation_id}/accept', { params, body }),
			)
		},
		onSettled: (_, error) => {
			key.settle(error)
		},
		onSuccess: async () => {
			opened.forget()
			// What was known before this is about someone who was not in the workspace.
			client.removeQueries({ queryKey: meQuery.queryKey })
			client.removeQueries({ queryKey: workspaceQuery(link.workspace).queryKey })
			await navigate({ to: '/w/$workspaceId', params: { workspaceId: link.workspace }, replace: true })
		},
		onError: (error) => {
			// The link ended meanwhile, or the person got in another way. The page then says which.
			if (error instanceof ApiError && ['not_found', 'already_exists'].includes(error.code))
				return client.invalidateQueries({ queryKey: previewQuery(link).queryKey })
			return undefined
		},
	})
	const limited = accept.error instanceof ApiError && accept.error.code === 'forbidden'
	const role = text.roles[preview.role]
	return (
		<div className="grid gap-6">
			<div className="grid gap-2">
				<p className="text-soft">{text.join.title}</p>
				<h1 className="wrap-anywhere">{preview.workspace_name}</h1>
			</div>
			<dl className="grid gap-4 rounded-xl border border-line bg-sheet p-4">
				<div className="grid gap-0.5">
					<dt className="text-sm text-soft">{text.join.role}</dt>
					<dd className="font-medium">{role.name}</dd>
					<dd className="text-sm text-soft">{role.may}</dd>
				</div>
				{session.data?.name && (
					<div className="grid gap-0.5">
						<dt className="text-sm text-soft">{text.join.as}</dt>
						<dd className="font-medium wrap-anywhere">{session.data.name}</dd>
						<dd className="text-sm text-soft">{text.join.asHint}</dd>
					</div>
				)}
				<div className="grid gap-0.5">
					<dt className="text-sm text-soft">{text.join.until}</dt>
					<dd>{shortDate(preview.expires_at, text)}</dd>
				</div>
			</dl>
			{limited && (
				<p role="alert" className="rounded-lg bg-bad-sheet p-4">
					{text.join.limited}
				</p>
			)}
			{accept.error && !limited && <Problem error={accept.error} />}
			<div className="flex flex-wrap gap-3">
				<Button
					look="main"
					disabled={accept.isPending}
					onClick={() => {
						accept.mutate()
					}}
				>
					{accept.isPending ? text.join.joining : text.join.accept}
				</Button>
				<Button
					disabled={accept.isPending}
					onClick={() => {
						opened.forget()
						void navigate({ to: '/', replace: true })
					}}
				>
					{text.join.decline}
				</Button>
			</div>
		</div>
	)
}

function Offer({ link }: { link: InvitationLink }) {
	const text = useText()
	const preview = useQuery(previewQuery(link))
	if (preview.error instanceof ApiError && preview.error.code === 'not_found')
		return <Dead title={text.join.gone} why={text.join.goneText} />
	if (preview.data?.current_role) return <Here link={link} preview={preview.data} />
	if (preview.data) return <Confirm link={link} preview={preview.data} />
	if (preview.error) return <Problem error={preview.error} retry={preview.refetch} />
	return <Loading />
}

export function Join(): ReactElement {
	const text = useText()
	const [kept] = useState(opened.read)
	const link = kept === null ? undefined : readLink(kept)
	if (link) return <Offer link={link} />
	if (kept !== null) return <Dead title={text.join.gone} why={text.join.goneText} />
	return <Dead title={text.join.again} why={text.join.againText} />
}
