import { Link } from '@tanstack/react-router'
import type { ReactElement } from 'react'
import { useText, useTitle } from '../i18n/index.ts'
import { Button, mainLink } from '../ui/Button.tsx'

export function NotFound(): ReactElement {
	const text = useText()
	useTitle(text.notFound.title)
	return (
		<div className="grid justify-items-start gap-6">
			<h1>{text.notFound.title}</h1>
			<p className="text-soft">{text.notFound.text}</p>
			<Link to="/" className={mainLink}>
				{text.notFound.home}
			</Link>
		</div>
	)
}

/** The board itself has a fault. */
export function Crash(): ReactElement {
	const text = useText()
	useTitle(text.crash.title)
	return (
		<main className="mx-auto grid max-w-3xl justify-items-start gap-6 px-4 py-12">
			<h1>{text.crash.title}</h1>
			<p className="text-soft">{text.crash.text}</p>
			<Button
				look="main"
				onClick={() => {
					window.location.reload()
				}}
			>
				{text.crash.reload}
			</Button>
		</main>
	)
}
