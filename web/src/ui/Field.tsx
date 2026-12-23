import { useId, type ComponentProps } from 'react'

interface Props extends Omit<ComponentProps<'input'>, 'id' | 'className'> {
	label: string
	hint?: string
	/** What is wrong with the input, in plain words. */
	problem?: string | undefined
	narrow?: boolean
}

export function Field({ label, hint, problem, narrow = false, ...input }: Props) {
	const id = useId()
	const notes = [hint && `${id}-hint`, problem && `${id}-problem`].filter(Boolean).join(' ')
	return (
		<div className="grid gap-1.5">
			<label htmlFor={id} className="font-medium">
				{label}
			</label>
			<input
				{...input}
				id={id}
				aria-invalid={problem ? true : undefined}
				aria-describedby={notes || undefined}
				className={`min-h-11 w-full rounded-lg border border-edge bg-sheet px-3 aria-invalid:border-bad ${narrow ? 'max-w-48' : ''}`}
			/>
			{problem && (
				<p id={`${id}-problem`} className="text-bad">
					{problem}
				</p>
			)}
			{hint && (
				<p id={`${id}-hint`} className="text-sm text-soft">
					{hint}
				</p>
			)}
		</div>
	)
}
