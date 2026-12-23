import createClient from 'openapi-fetch'
import type { components, paths } from './schema.gen.ts'

type Schemas = components['schemas']
export type Me = Schemas['Me']
export type MyOrganization = Schemas['MyOrganization']
export type OrganizationAccess = Schemas['OrganizationAccess']
export type WorkspacePlace = Schemas['WorkspacePlace']
export type Member = Schemas['Member']
export type Role = Schemas['Role']
export type Workspace = Schemas['Workspace']
export type Invitation = Schemas['Invitation']
export type NewInvitation = Schemas['NewInvitation']
export type InvitationPreview = Schemas['InvitationPreview']
export type CreateWorkspace = Schemas['CreateWorkspace']
export type ErrorCode = Schemas['ErrorCode']

export const api = createClient<paths>({ baseUrl: '', credentials: 'same-origin' })

/** Guild refused a request, or could not be reached. */
export class ApiError extends Error {
	readonly code: ErrorCode | 'offline'
	/** Names the request in Guild's log. */
	readonly requestId: string | undefined

	constructor(code: ErrorCode | 'offline', requestId?: string) {
		super(code)
		this.code = code
		this.requestId = requestId
	}

	/** Whether the same request can work a moment later. */
	get passes(): boolean {
		return [
			'offline',
			'internal',
			'unavailable',
			'identity_unavailable',
			'rate_limited',
			'idempotency_in_flight',
		].includes(this.code)
	}
}

/** Something between the browser and Guild can answer too, and then there is no problem document. */
function toError(body: unknown): ApiError {
	const problem =
		typeof body === 'object' && body !== null ? (body as { code?: unknown; request_id?: unknown }) : {}
	if (typeof problem.code !== 'string') return new ApiError('unavailable')
	const id = typeof problem.request_id === 'string' ? problem.request_id : undefined
	return new ApiError(problem.code as ErrorCode, id)
}

/** The body of a good answer. Everything else is thrown as an `ApiError`. */
export async function take<T>(call: Promise<{ data?: T; error?: unknown; response: Response }>): Promise<T> {
	let answer
	try {
		answer = await call
	} catch {
		throw new ApiError('offline')
	}
	if (!answer.response.ok) throw toError(answer.error)
	return answer.data as T
}

/** The board's own addresses, which are not part of the API. */
export async function board<T>(path: '/auth/session' | '/auth/sign-out', method: 'GET' | 'POST'): Promise<T> {
	const send = async () => {
		const response = await fetch(path, { method })
		const body: unknown = response.status === 204 ? undefined : await response.json().catch(() => undefined)
		return { data: body as T, error: body, response }
	}
	return take(send())
}

/**
 * Keys for one form. The same input keeps its key while nobody knows whether it arrived, so that pressing the
 * button again never does it twice. A clear refusal or another input needs a new key.
 */
export class RepeatKey {
	#key: string | undefined
	#input: string | undefined

	for(input: unknown): string {
		const text = JSON.stringify(input)
		if (this.#key === undefined || this.#input !== text) {
			this.#key = crypto.randomUUID()
			this.#input = text
		}
		return this.#key
	}

	/** Call this with every outcome. */
	settle(error: unknown) {
		if (!(error instanceof ApiError && error.passes)) this.#key = undefined
	}
}
