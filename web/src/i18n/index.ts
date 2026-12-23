import { createContext, useContext, useEffect } from 'react'
import { en, type Messages } from './en.ts'
import { zh } from './zh.ts'

export type { Messages }
export const languages = { en: { name: 'English', messages: en }, zh: { name: '简体中文', messages: zh } }
export type Language = keyof typeof languages

/** The first language of the browser that the board has. */
export function pickLanguage(kept: string | null, wanted: readonly string[]): Language {
	if (kept === 'en' || kept === 'zh') return kept
	const known = wanted
		.map((tag) => tag.toLowerCase().split('-')[0])
		.find((tag) => tag === 'en' || tag === 'zh')
	return known ?? 'en'
}

export const LanguageContext = createContext<{ language: Language; change: (language: Language) => void }>({
	language: 'en',
	change: () => undefined,
})

export const useText = (): Messages => languages[useContext(LanguageContext).language].messages

/** Names the page in the browser's tab. */
export function useTitle(title: string) {
	const { app } = useText()
	useEffect(() => {
		document.title = title === app ? app : `${title} · ${app}`
	}, [title, app])
}
