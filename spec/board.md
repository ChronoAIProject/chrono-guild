# The web board

The web board is for administration, and for checking that a workspace is healthy. Products use the [API](http.md) and the [client](../docs/kit.md) for everything else. This page says what the board does, how it signs people in, and how invitation links work.

## What it does

- **Sign-in.** People sign in and out with NyxID.
- **Workspaces.** A person creates a workspace for themselves, or for an organization in which they are an admin, and chooses [who of the organization can enter it](security.md#organizations). They open the workspaces they are in, and those that their organizations open to them. Admins and owners rename a workspace. Owners archive it and use it again.
- **People and roles.** Everyone in a workspace sees who is in it, and what each role may do.
- **Invitation links.** Admins and owners [invite people](#inviting-people), and see and revoke the open links.

## What holds for every screen

- A person who has never seen Guild can sign in, create a workspace and invite someone, with no help.
- Every screen says what to do next when it is empty. Every error says in plain words what happened, and offers to try again where that can help.
- It offers only what the person's role allows. Guild still checks every request, so the board is never the one that decides.
- It is complete in English and Simplified Chinese. It works on a phone, with the keyboard alone, with a screen reader, and in light and dark.
- It uses the public [API](http.md) and nothing else, so whatever the board can do, a product can do too.
- Text from people and agents is [untrusted](security.md#untrusted-text). The board never shows it as raw HTML and never loads a remote image by itself.

## Signing in

Guild serves the board from its own address. The browser holds a random cookie, and Guild holds NyxID's tokens. A script on the page can read neither. Guild asks NyxID for the person's name and, with `org_memberships:read`, for their organizations. While NyxID does not tell them, the board offers only workspaces of one's own.

```mermaid
sequenceDiagram
	participant B as Browser
	participant G as Guild
	participant N as NyxID
	B->>G: GET /auth/sign-in
	G-->>B: to NyxID, with state and a PKCE challenge
	B->>N: signs in and agrees
	N-->>B: to /auth/callback, with a code
	B->>G: GET /auth/callback
	G->>N: the code and the PKCE verifier
	N-->>G: access token and refresh token
	Note over G: checks the token like any other, then seals both
	G-->>B: the session cookie, and back to the page
	B->>G: API request with the cookie
	Note over G: goes on with the session's access token
```

1. **Only the browser that began a sign-in can finish it.** Guild derives `state` and the PKCE verifier from a secret in a cookie that lasts 10 minutes.
2. **The session cookie** is `HttpOnly`, `Secure` and `SameSite=Strict`, and belongs to this one host. The database holds only its hash.
3. **A request with the cookie passes every check that a token passes.** Guild adds the session's access token to it, and NyxID still confirms the person at that moment for [what needs a person](security.md#what-needs-a-person). An `Authorization` header in the request counts instead of the cookie.
4. **Another site cannot use the cookie.** A change needs an `Origin` that is exactly the board's address. A request that the browser marks as coming from another site is refused, also for reading.
5. **Guild renews the access token** 30 seconds before it ends. Only one replica at a time does so for a session, because NyxID takes each refresh token once. New tokens of another person end the session.
6. **A session ends** when the person signs out, when NyxID no longer renews it, after 7 days without use, and after 30 days in any case. It ends when NyxID says that all sign-ins of the person were ended, or that the person was disabled. It also ends when the person is [erased](../docs/decisions/0008-erase-a-person.md) and is active in no other workspace. Signing out also withdraws the refresh token at NyxID. It does not sign the person out of NyxID.
7. **The page may load only its own files.** Its content policy allows no script or style from elsewhere, none inside the page, no frame around it, and no text that turns into HTML.

| Address | What it does |
| --- | --- |
| `GET /auth/sign-in` | Sends the browser to NyxID. A page to return to can follow, if it is one of the board |
| `GET /auth/callback` | Finishes a sign-in. This is the address to register in NyxID |
| `GET /auth/session` | Says what NyxID calls the person, or `unauthenticated` |
| `POST /auth/sign-out` | Ends the session |

These addresses belong to the board. They are not part of the contract and can change.

## Inviting people

An admin or owner makes an invitation link and sends it to one person, by any means they like. Guild never looks people up by email, because that would tell anyone who has an account. The person signs in, sees the name of the workspace and their role there, and decides.

1. **What a link gives.** An admin's link gives at most `member` and an owner's at most `admin`. No link gives `owner`. Whoever is in the workspace already keeps their role, and the link stays unused.
2. **A link works once**, for 7 days. A workspace has at most 50 open links. Its admins and owners see all of them and can revoke each.
3. **The token is a secret.** Guild keeps only its hash and shows it only when the link is made. In a link it stands after the `#`, which a browser sends to nobody, so it is in no log and no `Referer` header. The board takes it out of the address at once and keeps it in that one tab until the person has decided. It goes to Guild only in the body of a request. Audit records name the link by its id.
4. **One answer for every link that does not work.** An unknown, used, revoked or expired link, a wrong token and an unknown workspace all get the same `not_found`. Someone who is not signed in gets `unauthenticated` for every link, also for one that works.
5. **A link ends with the right to make it.** When a person leaves the workspace or is removed, or their role no longer allows the link, it ends in the same moment. Archiving the workspace ends all its links. An ended link never works again, also when the person gets the role back or the workspace is used again.
6. **In a workspace of an organization**, the role that a person has in the organization also limits what a link gives. Guild asks for it when someone accepts, for that person and for the maker of the link. While the maker's role there is too low, the link does not work. While Guild cannot ask, nobody joins such a workspace with a link.
7. **An erasure** leaves no link of the person, because they are removed from the workspace before it. With a whole workspace, its links go too.

## How it is built

`web/` holds a React application in TypeScript. The types of the API are generated from [openapi.json](openapi.json) at each build, so a change to the contract that the board does not follow fails the build. The [image](../docs/deployment.md#the-image) contains the built files, and Guild serves them from memory. The browser tests in `web/e2e` use a real Guild with MongoDB and Valkey. Only NyxID is a stand-in.
