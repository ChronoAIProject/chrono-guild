import { useContext, useId, useState } from 'react'
import { LanguageContext, languages, useText, type Language } from '../i18n/index.ts'
import { kept } from '../lib/kept.ts'

const themes = ['system', 'light', 'dark'] as const
type Theme = (typeof themes)[number]

const select = 'min-h-11 rounded-lg border border-edge bg-sheet px-3'

export function LanguageChoice() {
	const { language, change } = useContext(LanguageContext)
	const text = useText()
	const id = useId()
	return (
		<div className="grid gap-1.5">
			<label htmlFor={id} className="text-sm text-soft">
				{text.account.language}
			</label>
			<select
				id={id}
				className={select}
				value={language}
				onChange={(e) => {
					change(e.target.value as Language)
				}}
			>
				{Object.entries(languages).map(([key, { name }]) => (
					<option key={key} value={key}>
						{name}
					</option>
				))}
			</select>
		</div>
	)
}

export function ThemeChoice() {
	const text = useText()
	const id = useId()
	const [theme, setTheme] = useState<Theme>(
		() => themes.find((known) => known === kept.read('theme')) ?? 'system',
	)
	const change = (next: Theme) => {
		setTheme(next)
		kept.write('theme', next)
		if (next === 'system') delete document.documentElement.dataset['theme']
		else document.documentElement.dataset['theme'] = next
	}
	return (
		<div className="grid gap-1.5">
			<label htmlFor={id} className="text-sm text-soft">
				{text.account.theme}
			</label>
			<select
				id={id}
				className={select}
				value={theme}
				onChange={(e) => {
					change(e.target.value as Theme)
				}}
			>
				{themes.map((known) => (
					<option key={known} value={known}>
						{text.account.themes[known]}
					</option>
				))}
			</select>
		</div>
	)
}
