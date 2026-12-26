// A stand-in for NyxID that a browser can use. Anyone signs in by typing a name, and the name in small
// letters is the subject. The addresses under `/test/` are for tests only.
import { createHash, generateKeyPairSync, randomUUID, sign } from 'node:crypto'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'

export const CLIENT = 'board'
export const GUILD = { id: 'guild', secret: 'guild-secret' }
const SCOPES = 'openid profile org_memberships:read'
/** The service accounts of the example products. */
export const PRODUCTS = ['svc-assistant', 'svc-hosted']
/** The role that platform administrators have. */
export const OPERATOR = 'guild-operator'
const LIFETIME = 900

interface Code {
	name: string
	scope: string
	challenge: string
	nonce: string
	back: string
}

const encode = (value: object) => Buffer.from(JSON.stringify(value)).toString('base64url')
const escape = (text: string) => text.replace(/[&<>"]/g, (sign) => `&#${sign.charCodeAt(0)};`)

function subjectOf(token: string): string {
	// Guild also asks about no token at all, only to hear whether NyxID answers.
	const claims = Buffer.from(token.split('.')[1] ?? '', 'base64url').toString() || '{}'
	return (JSON.parse(claims) as { sub?: string }).sub ?? ''
}

async function text(request: IncomingMessage): Promise<string> {
	const parts: Buffer[] = []
	for await (const part of request) parts.push(part as Buffer)
	return Buffer.concat(parts).toString()
}

const form = async (request: IncomingMessage) => new URLSearchParams(await text(request))
const body = async (request: IncomingMessage): Promise<unknown> => JSON.parse(await text(request))

interface Organization {
	name: string
	/** By subject. */
	roles: Map<string, string>
}

export function startNyxId(url: string, issuer: string) {
	const keys = generateKeyPairSync('rsa', { modulusLength: 2048 })
	const codes = new Map<string, Code>()
	const refreshTokens = new Map<string, { name: string; scope: string }>()
	const organizations = new Map<string, Organization>()
	/** Subjects about whom it does not answer, and those whom it has signed out everywhere. */
	const silent = new Set<string>()
	const revoked = new Set<string>()
	const operators = new Set<string>()

	const signed = (name: string, rest: object) => {
		const now = Math.floor(Date.now() / 1000)
		const claims = { sub: name.toLowerCase(), name, iss: issuer, iat: now, exp: now + LIFETIME, ...rest }
		const text = `${encode({ alg: 'RS256', kid: 'one', typ: 'JWT' })}.${encode(claims)}`
		return `${text}.${sign('RSA-SHA256', Buffer.from(text), keys.privateKey).toString('base64url')}`
	}
	const access = (name: string, scope: string, of: object = { client_id: CLIENT }) =>
		signed(name, { aud: issuer, jti: randomUUID(), scope, token_type: 'access', ...of })

	const token = (asked: URLSearchParams): [number, object] => {
		const field = (name: string) => asked.get(name) ?? ''
		const take = <T>(from: Map<string, T>, key: string) => {
			const value = from.get(key)
			from.delete(key)
			return value
		}
		let known: { name: string; scope: string; nonce?: string } | undefined
		if (field('grant_type') === 'refresh_token') {
			known = take(refreshTokens, field('refresh_token'))
		} else {
			const proof = createHash('sha256').update(field('code_verifier')).digest('base64url')
			const code = take(codes, field('code'))
			if (code?.challenge === proof && code.back === field('redirect_uri')) known = code
		}
		if (!known || revoked.has(known.name.toLowerCase())) return [400, { error: 'invalid_grant' }]
		const { name, scope, nonce } = known
		if (silent.has(name.toLowerCase())) return [503, {}]
		const refresh = randomUUID()
		refreshTokens.set(refresh, { name, scope })
		return [
			200,
			{
				access_token: access(name, scope),
				refresh_token: refresh,
				// Only a sign-in has one. It names the person to the client that began it.
				...(nonce === undefined ? {} : { id_token: signed(name, { aud: CLIENT, nonce }) }),
				expires_in: LIFETIME,
				token_type: 'Bearer',
			},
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
					const field = (name: string) => query.get(name) ?? ''
					const known = { name: field('name'), scope: field('scope'), back: field('redirect_uri') }
					codes.set(code, { ...known, challenge, nonce: field('nonce') })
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
				const said = JSON.parse(Buffer.from(claims, 'base64url').toString()) as { sub: string; scope: string }
				if (!said.scope.split(' ').includes('org_memberships:read')) return json(200, said)
				const theirs = [...organizations].flatMap(([org_id, { name, roles }]) => {
					const role = roles.get(said.sub)
					return role ? [{ org_id, role, name }] : []
				})
				return json(200, { ...said, org_memberships: theirs })
			}
			case '/oauth/organization-memberships': {
				const basic = Buffer.from(`${GUILD.id}:${GUILD.secret}`).toString('base64')
				if (request.headers.authorization !== `Basic ${basic}`) return json(401, { error: 'invalid_client' })
				const { checks } = (await body(request)) as { checks: { organization_id: string; subject: string }[] }
				const memberships = checks.map((check) => ({
					...check,
					role: organizations.get(check.organization_id)?.roles.get(check.subject) ?? null,
				}))
				return json(200, { memberships })
			}
			case '/oauth/introspect': {
				const asked = await form(request)
				const subject = subjectOf(asked.get('token') ?? '')
				if (silent.has(subject)) return json(503, {})
				const trusted = asked.get('client_id') === GUILD.id && asked.get('client_secret') === GUILD.secret
				if (!trusted || !subject || revoked.has(subject)) return json(200, { active: false })
				const roles = operators.has(subject) ? [OPERATOR] : []
				return json(200, { active: true, sub: subject, token_type: 'access', roles })
			}
			case '/test/token':
				return json(200, { token: access(query.get('name') ?? '', SCOPES) })
			case '/test/service':
				return json(200, { token: access(query.get('name') ?? '', '', { sa: true }) })
			case '/test/organization': {
				const { id, name, roles } = (await body(request)) as {
					id: string
					name: string
					roles: Record<string, string>
				}
				organizations.set(id, { name, roles: new Map(Object.entries(roles)) })
				return json(200, {})
			}
			case '/test/person': {
				const subject = (query.get('name') ?? '').toLowerCase()
				for (const [set, name] of [
					[silent, 'silent'],
					[revoked, 'revoked'],
					[operators, 'operator'],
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
	// Guild keeps its connections open for its next question. Without this, the stand-in closes one
	// after five quiet seconds, and a question sent at that moment gets no answer.
	server.keepAliveTimeout = 0
	server.listen(Number(new URL(url).port), 'localhost')
	return server
}
