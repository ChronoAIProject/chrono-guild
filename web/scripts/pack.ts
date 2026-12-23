// Packs each text file of the build once, so that the service never has to.
import { readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { brotliCompressSync } from 'node:zlib'

const folder = join(import.meta.dirname, '../dist')
for (const name of readdirSync(folder, { recursive: true, encoding: 'utf8' })) {
	if (!/\.(js|css|html|svg)$/.test(name)) continue
	writeFileSync(join(folder, `${name}.br`), brotliCompressSync(readFileSync(join(folder, name))))
}
