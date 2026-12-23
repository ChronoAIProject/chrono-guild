// A stand-in for NyxID that a browser can use. Anyone signs in by typing a name, and the name in small
// letters is the subject. The addresses under `/test/` are for tests only.
import { createHash, generateKeyPairSync, randomUUID, sign } from 'node:crypto'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'

export const CLIENT = 'board'
export const GUILD = { id: 'guild', secret: 'guild-secret' }
const LIFETIME = 900

interface Code {
	name: string
	challenge: string
	back: string
}

const encode = (value: object) => Buffer.from(JSON.stringify(value)).toString('base64url')
const escape = (text: string) => text.replace(/[&<>"]/g, (sign) => `&#${sign.charCodeAt(0)};`)

function subjectOf(token: string): string {
	// Guild also asks about no token at all, only to hear whether NyxID answers.
	const claims = Buffer.from(token.split('.')[1] ?? '', 'base64url').toString() || '{}'
	return (JSON.parse(claims) as { sub?: string }).sub ?? ''
}

async function form(request: IncomingMessage): Promise<URLSearchParams> {
	const parts: Buffer[] = []
	for await (const part of request) parts.push(part as Buffer)
	return new URLSearchParams(Buffer.concat(parts).toString())
}

export function startNyxId(url: string, issuer: string) {
	const keys = generateKeyPairSync('rsa', { modulusLength: 2048 })
	const codes = new Map<string, Code>()
	const refreshTokens = new Map<string, string>()
	/** Subjects about whom it does not answer, and those whom it has signed out everywhere. */
	const silent = new Set<string>()
	const revoked = new Set<string>()

	const access = (name: string) => {
		const now = Math.floor(Date.now() / 1000)
		const claims = { sub: name.toLowerCase(), name, iss: issuer, aud: issuer, iat: now, exp: now + LIFETIME }
		const rest = { jti: randomUUID(), scope: 'openid profile', token_type: 'access', client_id: CLIENT }
		const text = `${encode({ alg: 'RS256', kid: 'one', typ: 'JWT' })}.${encode({ ...claims, ...rest })}`
		return `${text}.${sign('RSA-SHA256', Buffer.from(text), keys.privateKey).toString('base64url')}`
	}

	const token = (asked: URLSearchParams): [number, object] => {
		const field = (name: string) => asked.get(name) ?? ''
		const take = <T>(from: Map<string, T>, key: string) => {
			const value = from.get(key)
			from.delete(key)
			return value
		}
		let name: string | undefined
		if (field('grant_type') === 'refresh_token') {
			name = take(refreshTokens, field('refresh_token'))
		} else {
			const proof = createHash('sha256').update(field('code_verifier')).digest('base64url')
			const code = take(codes, field('code'))
			if (code?.challenge === proof && code.back === field('redirect_uri')) name = code.name
		}
		if (name === undefined || revoked.has(name.toLowerCase())) return [400, { error: 'invalid_grant' }]
		if (silent.has(name.toLowerCase())) return [503, {}]
		const refresh = randomUUID()
		refreshTokens.set(refresh, name)
		return [
			200,
			{ access_token: access(name), refresh_token: refresh, expires_in: LIFETIME, token_type: 'Bearer' },
		]
	}

	const serve = async (request: IncomingMessage, response: ServerResponse) => {
		const { pathname, searchParams: query } = new URL(request.url ?? '/', url)
		const json = (status: number, body: object) =>
			response.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body))
		switch (pathname) {
			case '/.well-known/jwks.json': {
				const key = { ...keys.publicKey.export({ format: 'jwk' }), use: 'sig', alg: 'RS256', kid: 'one' }
				return json(200, { keys: [key] })
			}
			case '/oauth/authorize': {
				const hidden = [...query].map(
					([name, value]) => `<input type="hidden" name="${escape(name)}" value="${escape(value)}">`,
				)
				const page = `<!doctype html><html lang="en"><title>NyxID stand-in</title><h1>NyxID stand-in</h1>
					<form action="/decide">${hidden.join('')}<label>Your name <input name="name"></label>
					<button name="do" value="allow">Continue</button><button name="do" value="cancel">Cancel</button></form>`
				return response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' }).end(page)
			}
			case '/decide': {
				const back = new URL(query.get('redirect_uri') ?? '')
				back.searchParams.set('state', query.get('state') ?? '')
				if (query.get('do') === 'allow') {
					const code = randomUUID()
					const challenge = query.get('code_challenge') ?? ''
					codes.set(code, { name: query.get('name') ?? '', challenge, back: query.get('redirect_uri') ?? '' })
					back.searchParams.set('code', code)
				} else back.searchParams.set('error', 'access_denied')
				return response.writeHead(303, { location: back.href }).end()
			}
			case '/oauth/token':
				return json(...token(await form(request)))
			case '/oauth/revoke':
				refreshTokens.delete((await form(request)).get('token') ?? '')
				return json(200, {})
			case '/oauth/userinfo': {
				const claims = (request.headers.authorization ?? '').split('.')[1] ?? ''
				return json(200, JSON.parse(Buffer.from(claims, 'base64url').toString()) as object)
			}
			case '/oauth/introspect': {
				const asked = await form(request)
				const subject = subjectOf(asked.get('token') ?? '')
				if (silent.has(subject)) return json(503, {})
				const trusted = asked.get('client_id') === GUILD.id && asked.get('client_secret') === GUILD.secret
				if (!trusted || !subject || revoked.has(subject)) return json(200, { active: false })
				return json(200, { active: true, sub: subject, token_type: 'access', roles: [] })
			}
			case '/test/token':
				return json(200, { token: access(query.get('name') ?? '') })
			case '/test/person': {
				const subject = (query.get('name') ?? '').toLowerCase()
				for (const [set, name] of [
					[silent, 'silent'],
					[revoked, 'revoked'],
				] as const)
					if (query.get('is') === name) set.add(subject)
					else set.delete(subject)
				return json(200, {})
			}
			default:
				return json(404, {})
		}
	}

	const server = createServer((request, response) => {
		serve(request, response).catch((error: unknown) => {
			console.error('the stand-in for NyxID failed', error)
			response.writeHead(500).end()
		})
	})
	server.listen(Number(new URL(url).port), 'localhost')
	return server
}
