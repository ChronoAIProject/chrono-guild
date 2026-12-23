import { ApiError } from '../api/client.ts'
import { useText, type Messages } from '../i18n/index.ts'
import { Button } from './Button.tsx'

function explain(error: unknown, { errors }: Messages): string {
	if (!(error instanceof ApiError)) return errors.other
	switch (error.code) {
		case 'offline':
			return errors.offline
		case 'unavailable':
		case 'idempotency_in_flight':
			return errors.busy
		case 'identity_unavailable':
			return errors.nyxid
		case 'rate_limited':
			return errors.limited
		case 'forbidden':
			return errors.forbidden
		case 'person_required':
			return errors.person
		case 'unauthenticated':
			return errors.signedOut
		case 'not_found':
			return errors.missing
		case 'invalid_state':
		case 'revision_mismatch':
			return errors.state
		case 'invalid_request':
		case 'payload_too_large':
			return errors.invalid
		default:
			return errors.other
	}
}

/** Says what went wrong, and offers to try again where that can help. */
export function Problem({ error, retry }: { error: unknown; retry?: () => unknown }) {
	const text = useText()
	const known = error instanceof ApiError ? error : undefined
	const quote = known === undefined || ['internal', 'invalid_request'].includes(known.code)
	return (
		<div role="alert" className="grid justify-items-start gap-3 rounded-lg bg-bad-sheet p-4">
			<p>{explain(error, text)}</p>
			{quote && known?.requestId && (
				<p className="text-sm break-all text-soft">{text.reference(known.requestId)}</p>
			)}
			{retry && (!known || known.passes) && <Button onClick={() => void retry()}>{text.retry}</Button>}
		</div>
	)
}

export function Loading() {
	const text = useText()
	return (
		<p role="status" className="py-8 text-soft">
			{text.loading}
		</p>
	)
}
