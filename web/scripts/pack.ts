// Packs each text file of the build once, so that the service never has to.
import { appendFileSync, readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { brotliCompressSync } from 'node:zlib'

const folder = join(import.meta.dirname, '../dist')
for (const name of readdirSync(folder, { recursive: true, encoding: 'utf8' })) {
	if (!/\.(js|css|html|svg)$/.test(name)) continue
	writeFileSync(join(folder, `${name}.br`), brotliCompressSync(readFileSync(join(folder, name))))
}

// Vite lists only the packages in the scripts, and the styles hold those of Tailwind.
const tailwind = readFileSync(join(import.meta.dirname, '../node_modules/tailwindcss/LICENSE'), 'utf8')
appendFileSync(join(folder, 'licenses.md'), `\n## tailwindcss (MIT)\n\n${tailwind}`)
