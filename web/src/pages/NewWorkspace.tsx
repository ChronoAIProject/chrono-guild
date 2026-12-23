import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { useRef, useState, type ReactElement, type SubmitEvent } from 'react'
import { api, ApiError, RepeatKey, take, type CreateWorkspace } from '../api/client.ts'
import { meQuery, workspaceQuery } from '../api/queries.ts'
import { useText, useTitle } from '../i18n/index.ts'
import { isCode, suggestCode } from '../lib/code.ts'
import { Button } from '../ui/Button.tsx'
import { Field } from '../ui/Field.tsx'
import { Loading, Problem } from '../ui/Problem.tsx'

function CreateForm({ subject }: { subject: string }) {
	const text = useText()
	const client = useQueryClient()
	const navigate = useNavigate()
	const form = useRef<HTMLFormElement>(null)
	const [key] = useState(() => new RepeatKey())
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
			await client.invalidateQueries({ queryKey: meQuery.queryKey })
			await navigate({ to: '/w/$workspaceId', params: { workspaceId: workspace.id } })
		},
	})
	const taken = create.error instanceof ApiError && create.error.code === 'already_exists'

	const clean = name.trim()
	const nameProblem =
		clean === '' ? text.create.nameMissing : clean.length > 100 ? text.create.nameLong : undefined
	const codeProblem = isCode(code) ? (taken ? text.create.codeTaken : undefined) : text.create.codeWrong

	const submit = (event: SubmitEvent) => {
		event.preventDefault()
		setChecked(true)
		if (nameProblem || !isCode(code)) {
			form.current?.querySelectorAll('input')[nameProblem ? 0 : 1]?.focus()
			return
		}
		create.mutate({ owner: { type: 'person', id: subject }, name: clean, key_prefix: code })
	}
	const edited = () => {
		if (create.isError) create.reset()
	}

	return (
		<form ref={form} noValidate onSubmit={submit} className="grid max-w-lg gap-6">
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
			{create.error && !taken && <Problem error={create.error} />}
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
	const me = useQuery(meQuery)
	return (
		<div className="grid gap-8">
			<div className="grid gap-2">
				<h1>{text.create.title}</h1>
				<p className="text-soft">{text.create.intro}</p>
			</div>
			{me.isPending && <Loading />}
			{me.error && !me.data && <Problem error={me.error} retry={me.refetch} />}
			{me.data && <CreateForm subject={me.data.subject} />}
		</div>
	)
}
