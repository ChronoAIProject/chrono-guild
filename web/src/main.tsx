import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider } from '@tanstack/react-router'
import { StrictMode, useEffect, useMemo, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { newQueryClient } from './api/queries.ts'
import './app.css'
import { LanguageContext, languages, pickLanguage, type Language } from './i18n/index.ts'
import { kept } from './lib/kept.ts'
import { router } from './router.tsx'

const client = newQueryClient()

function App() {
	const [language, setLanguage] = useState(() => pickLanguage(kept.read('language'), navigator.languages))
	useEffect(() => {
		document.documentElement.lang = languages[language].messages.locale
	}, [language])
	const choice = useMemo(() => {
		const change = (next: Language) => {
			kept.write('language', next)
			setLanguage(next)
		}
		return { language, change }
	}, [language])
	return (
		<LanguageContext value={choice}>
			<QueryClientProvider client={client}>
				<RouterProvider router={router} />
			</QueryClientProvider>
		</LanguageContext>
	)
}

const place = document.getElementById('root')
if (place)
	createRoot(place).render(
		<StrictMode>
			<App />
		</StrictMode>,
	)
