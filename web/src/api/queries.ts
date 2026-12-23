import {
	infiniteQueryOptions,
	MutationCache,
	QueryCache,
	QueryClient,
	queryOptions,
	useQueryClient,
} from '@tanstack/react-query'
import type { InvitationLink } from '../lib/invitation.ts'
import { api, ApiError, board, take, type Workspace } from './client.ts'

export interface Session {
	/** What NyxID calls the person. */
	name: string | null
}

/** Null if nobody is signed in on this browser. */
export const sessionQuery = queryOptions({
	queryKey: ['session'],
	queryFn: async () => {
		try {
			return await board<Session>('/auth/session', 'GET')
		} catch (error) {
			if (error instanceof ApiError && error.code === 'unauthenticated') return null
			throw error
		}
	},
	staleTime: Infinity,
})

/** Everything about where the person can work. */
export const ME = ['me']

/** Always asked again, because opening a workspace can enter it. */
export const placesQuery = queryOptions({
	queryKey: [...ME, 'places'],
	queryFn: ({ signal }) => take(api.GET('/v1/me/workspaces', { signal })),
	staleTime: 0,
})

/** Who the person is in one workspace. Ask only after the workspace was read, because that can enter it. */
export const meInQuery = (id: string) =>
	queryOptions({
		queryKey: [...ME, 'in', id],
		queryFn: ({ signal }) => take(api.GET('/v1/me', { signal })),
	})

const at = (id: string) => ({ params: { path: { workspace_id: id } } })

export const workspaceQuery = (id: string) =>
	queryOptions({
		queryKey: ['workspace', id],
		queryFn: ({ signal }) => take(api.GET('/v1/workspaces/{workspace_id}', { ...at(id), signal })),
	})

export const membersQuery = (id: string) =>
	infiniteQueryOptions({
		queryKey: ['workspace', id, 'members'],
		queryFn: ({ signal, pageParam }) => {
			const params = { path: { workspace_id: id }, query: { limit: 200, cursor: pageParam } }
			return take(api.GET('/v1/workspaces/{workspace_id}/members', { params, signal }))
		},
		initialPageParam: undefined as string | undefined,
		getNextPageParam: (page) => page.next_cursor ?? undefined,
	})

/** A workspace has at most 50 open links, so one page holds them all. */
export const invitationsQuery = (id: string) =>
	queryOptions({
		queryKey: ['workspace', id, 'invitations'],
		queryFn: ({ signal }) => {
			const params = { path: { workspace_id: id }, query: { limit: 200 } }
			return take(api.GET('/v1/workspaces/{workspace_id}/invitations', { params, signal }))
		},
	})

export const previewQuery = ({ workspace, invitation, token }: InvitationLink) =>
	queryOptions({
		queryKey: ['invitation', invitation],
		queryFn: ({ signal }) => {
			const params = { path: { workspace_id: workspace, invitation_id: invitation } }
			const body = { token }
			return take(
				api.POST('/v1/workspaces/{workspace_id}/invitations/{invitation_id}/preview', {
					params,
					body,
					signal,
				}),
			)
		},
	})

/** Shows a changed workspace at once, also in the list of workspaces. */
export function useShowWorkspace() {
	const client = useQueryClient()
	return async (workspace: Workspace) => {
		client.setQueryData(workspaceQuery(workspace.id).queryKey, workspace)
		await client.invalidateQueries({ queryKey: ME })
	}
}

export function newQueryClient(): QueryClient {
	const onError = (error: unknown) => {
		// The shell sees this and asks the person to sign in again.
		if (error instanceof ApiError && error.code === 'unauthenticated')
			client.setQueryData(sessionQuery.queryKey, null)
	}
	const client = new QueryClient({
		queryCache: new QueryCache({ onError }),
		mutationCache: new MutationCache({ onError }),
		defaultOptions: {
			queries: {
				staleTime: 5_000,
				retry: (count, error) => count < 2 && error instanceof ApiError && error.passes,
			},
			// A browser can be wrong about being offline, and then nothing would happen at all.
			mutations: { networkMode: 'always' },
		},
	})
	return client
}
