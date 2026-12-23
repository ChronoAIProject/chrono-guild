import { useId, type ComponentProps } from 'react'

interface Props extends Omit<ComponentProps<'select'>, 'id' | 'className'> {
	label: string
	hint?: string
}

export function Select({ label, hint, ...select }: Props) {
	const id = useId()
	return (
		<div className="grid gap-1.5">
			<label htmlFor={id} className="font-medium">
				{label}
			</label>
			<select
				{...select}
				id={id}
				aria-describedby={hint && `${id}-hint`}
				className="min-h-11 w-full rounded-lg border border-edge bg-sheet px-3"
			/>
			{hint && (
				<p id={`${id}-hint`} className="text-sm text-soft">
					{hint}
				</p>
			)}
		</div>
	)
}
