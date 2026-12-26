import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { useRef, useState, type ReactElement, type SubmitEvent } from 'react'
import {
	api,
	ApiError,
	RepeatKey,
	take,
	type CreateWorkspace,
	type MyOrganization,
	type OrganizationAccess,
} from '../api/client.ts'
import { ME, placesQuery, workspaceQuery } from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { isCode, suggestCode } from '../lib/code.ts'
import { Button } from '../ui/Button.tsx'
import { Field } from '../ui/Field.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'
import { Select } from '../ui/Select.tsx'

interface Props {
	subject: string
	/** Those for which the person can create one. */
	organizations: MyOrganization[]
}

function CreateForm({ subject, organizations }: Props) {
	const text = useText()
	const client = useQueryClient()
	const navigate = useNavigate()
	const form = useRef<HTMLFormElement>(null)
	const [key] = useState(() => new RepeatKey())
	const [owner, setOwner] = useState('')
	const organization = organizations.find(({ id }) => id === owner)
	const [access, setAccess] = useState<OrganizationAccess>('members')
	const [name, setName] = useState('')
	const [ownCode, setOwnCode] = useState<string>()
	const [checked, setChecked] = useState(false)
	const code = ownCode ?? suggestCode(name)

	const create = useMutation({
		mutationFn: (body: CreateWorkspace) => {
			const params = { header: { 'Idempotency-Key': key.for(body) } }
			return take(api.POST('/v1/workspaces', { params, body }))
		},
		onSettled: (_, error) => {
			key.settle(error)
		},
		onSuccess: async (workspace) => {
			client.setQueryData(workspaceQuery(workspace.id).queryKey, workspace)
			await client.invalidateQueries({ queryKey: ME })
			await navigate({ to: '/w/$workspaceId', params: { workspaceId: workspace.id } })
		},
	})
	const refused = create.error instanceof ApiError ? create.error.code : undefined
	const taken = refused === 'already_exists'
	const forbidden = refused === 'forbidden' && organization !== undefined

	const clean = name.trim()
	const nameProblem =
		clean === '' ? text.create.nameMissing : clean.length > 100 ? text.create.nameLong : undefined
	const codeProblem = isCode(code)
		? taken
			? organization
				? text.create.codeTakenThere
				: text.create.codeTaken
			: undefined
		: text.create.codeWrong

	const submit = (event: SubmitEvent) => {
		event.preventDefault()
		setChecked(true)
		if (nameProblem || !isCode(code)) {
			form.current?.querySelectorAll('input')[nameProblem ? 0 : 1]?.focus()
			return
		}
		// It never changes, and NyxID's agents work only where the unit is this one.
		const body = { name: clean, key_prefix: code, spend_unit: 'credit' }
		if (organization) {
			const whose = { type: 'organization', id: organization.id } as const
			create.mutate({ ...body, owner: whose, organization_access: access })
		} else create.mutate({ ...body, owner: { type: 'person', id: subject } })
	}
	const edited = () => {
		if (create.isError) create.reset()
	}

	return (
		<form ref={form} noValidate onSubmit={submit} className="grid max-w-lg gap-6">
			{organizations.length > 0 ? (
				<Select
					label={text.create.owner}
					hint={organization ? text.create.ownerHint : text.create.intro}
					value={owner}
					onChange={(event) => {
						setOwner(event.target.value)
						edited()
					}}
				>
					<option value="">{text.create.me}</option>
					{organizations.map(({ id, name }) => (
						<option key={id} value={id}>
							{name ?? id}
						</option>
					))}
				</Select>
			) : (
				<p className="text-soft">{text.create.intro}</p>
			)}
			{organization && (
				<Select
					label={text.create.access}
					hint={text.create.accesses[access === 'members' ? 'members' : 'invite_only'].hint}
					value={access}
					onChange={(event) => {
						setAccess(event.target.value as OrganizationAccess)
						edited()
					}}
				>
					<option value="members">{text.create.accesses.members.name}</option>
					<option value="invite_only">{text.create.accesses.invite_only.name}</option>
				</Select>
			)}
			<Field
				label={text.create.name}
				hint={text.create.nameHint}
				problem={checked ? nameProblem : undefined}
				value={name}
				autoComplete="off"
				required
				onChange={(event) => {
					setName(event.target.value)
					edited()
				}}
			/>
			<Field
				label={text.create.code}
				hint={text.create.codeHint(isCode(code) ? code : 'WORK')}
				problem={checked ? codeProblem : undefined}
				value={code}
				narrow
				autoComplete="off"
				autoCapitalize="characters"
				spellCheck={false}
				maxLength={10}
				required
				onChange={(event) => {
					setOwnCode(event.target.value.toUpperCase())
					edited()
				}}
			/>
			{forbidden && (
				<p role="alert" className="rounded-lg bg-bad-sheet p-4">
					{text.create.forbidden}
				</p>
			)}
			{create.error && !taken && !forbidden && <Problem error={create.error} />}
			<div className="flex flex-wrap items-center gap-3">
				<Button type="submit" look="main" disabled={create.isPending}>
					{create.isPending ? text.create.submitting : text.create.submit}
				</Button>
				<Link to="/" className="inline-flex min-h-11 items-center rounded-lg px-4 text-soft hover:text-ink">
					{text.cancel}
				</Link>
			</div>
		</form>
	)
}

export function NewWorkspace(): ReactElement {
	const text = useText()
	useTitle(text.create.title)
	const mine = useQuery(placesQuery)
	return (
		<div className="grid gap-8">
			<h1>{text.create.title}</h1>
			{mine.isPending && <Loading />}
			{mine.error && !mine.data && <Problem error={mine.error} retry={mine.refetch} />}
			{mine.data && (
				<CreateForm
					subject={mine.data.subject}
					organizations={(mine.data.organizations ?? []).filter(({ role }) => role === 'admin')}
				/>
			)}
		</div>
	)
}
