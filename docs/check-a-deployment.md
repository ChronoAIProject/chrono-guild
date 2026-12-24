# Check a deployment

`scripts/check_deployment.py` checks what unit tests cannot show for your own installation. It works through the public operations only. It makes its own workspace for each part and archives it at the end, so use a test deployment. The person needs room for one more [workspace and runtime](deployment.md#limits).

It needs Python 3.9 or later, and Git for the runner. To try it without a deployment, run `cargo build -p guild-service -p guild-runner` and then `scripts/check_deployment.py --mock restart runner viewer key`.

## What it needs

| Variable | Value |
| --- | --- |
| `GUILD_URL` | The address of Guild, without `/v1` |
| `GUILD_CHECK_PERSON_TOKEN` | An access token of a signed-in person, from one of the `GUILD_NYXID_PEOPLE_CLIENTS` |
| `GUILD_CHECK_RUNTIME_TOKEN` | A token of one of the `GUILD_NYXID_SERVICE_ACCOUNTS`. Without it, the person's token is used for the runtime too |
| `GUILD_CHECK_VIEWER_TOKEN` | For `viewer`, an access token of a second signed-in person |
| `GUILD_CHECK_AGENT_KEY` | For `key`, a NyxID agent key of the first person that may use Guild's service |
| `GUILD_CHECK_PROXY_TOKEN` | For `key`, a sign-in that the proxy accepts, of whoever the runtime's token belongs to. Without it, the event stream of a runtime is not checked |

The script prints no token and writes none to a file. To set one without leaving it in the history of your shell, use `read -rs GUILD_CHECK_PERSON_TOKEN && export GUILD_CHECK_PERSON_TOKEN`. Take fresh tokens, because the script does not renew them. It ends with 0 only if every part passed and everything was archived.

## Failed work starts again

```sh
scripts/check_deployment.py restart
```

An agent fails its work for good. A person starts it again. The same work item is claimed at once under a higher fence, the first run can no longer submit, and the work gets done. The failure stays on the first run. Done work does not start again. This takes a few seconds.

## The runner

```sh
cargo build --release -p guild-runner
scripts/check_deployment.py runner
```

With [a downloaded one](runner.md#get-the-runner), set `GUILD_PROGRAMS` to its folder instead of the build. The [runner](runner.md) starts on your machine with a repository in a temporary folder. It checks its settings with `--check`, registers an agent and does two work items. During the second one the script kills it and starts it again, and it must go on with the same run. A small program stands in for the agent, so this needs no model and costs nothing. It takes about a minute.

To see a real agent work, name its program. It uses that program's own sign-in on your machine and makes a few model calls. It does one work item and leaves out the crash.

```sh
scripts/check_deployment.py runner --program claude
```

This does not show that a runner gets a new token when the old one ends. For that, run one with your own `token_command` for longer than a token lives, and give it work after that.

## What a viewer sees

You need an organization in NyxID in which the first person is an admin and the second one a viewer.

```sh
scripts/check_deployment.py viewer --organization <organization id>
```

1. The script creates a workspace of the organization, and checks that the second person finds it with the role `viewer` and was never in it.
2. It waits. Sign in on the web board as the second person. The entry "Deployment check" in the list says **Viewer** and **Open to you**. Do not open it, and press Enter.
3. The script reads the workspace as that person and tries to create work, which must be refused.
4. It waits again. Load the board again. The entry still says **Viewer**, and **Open to you** is gone. Press Enter.

Without a terminal, the script skips the two looks at the board and checks the rest.

## An agent with a key of its own

```sh
scripts/check_deployment.py key --key-id <id of the agent key> --proxy-url <address of Guild's service at NyxID's proxy>
```

The script [ties the key](../spec/workers.md#connect) to an agent. With the key alone, that agent hears of its work on a live stream, claims it, renews the lease, comments and submits. It does this once at the address of Guild and once through the proxy. Then a runtime opens its event stream through the proxy. This takes a few seconds.

A proxy often forwards only the headers that it knows. So each [header](../spec/http.md#headers) that a worker sends is in a call that cannot succeed without it, and the script says which one is missing. Run it again after every update of the proxy. Without `--proxy-url`, the script checks only the direct way and says so.

## An outage of MongoDB

**All work of the installation pauses while this runs.** Use a test deployment with the settings of the real one, and tell whoever uses it.

```sh
scripts/check_deployment.py outage
```

The [runner](#the-runner) starts as above, and a small program does two work items with leases of 60 seconds.

1. The script tells you to cut the connection between **every** replica of Guild and MongoDB. Take the way that your installation has, such as a firewall rule or a stopped database container. The open connections must end or go silent too. A rule that only refuses new ones changes nothing. The script notices the outage by itself.
2. The program ends its first work item at once. Guild cannot store the result yet. After a minute the lease of the second one has ended, and the script checks that the program stands still.
3. The script tells you to connect them again. The second work item must go on by itself. Both must get done on the run from before, and the event feed must say so once for each.

It takes two minutes and the time that you need. The tokens must live that long. After a failure the script asks you to connect them again before it ends, so that nothing stays cut off.

To leave both steps to the script, give it a command for each.

```sh
scripts/check_deployment.py outage --disconnect "docker pause <container>" --reconnect "docker unpause <container>"
```

## If something fails

The script says which step failed and with which answer of Guild. For the runner it also prints the end of its log.

| It says | Look at |
| --- | --- |
| `401` | The token ended, or its client or service account is not in the settings |
| `403` when it creates a workspace | The token does not prove that a person is there, or the person is not an admin of the organization |
| `409` with a limit | The person has as many workspaces or runtimes as they may. Archive some |
| `428` in `key` | The proxy drops the named header |
| `401` in `key` | Directly, the key may not use Guild's service, or its owner never signed in to Guild. Through the proxy, [`identity_include_principal`](../spec/integrations/nyxid.md#claims-that-keep-an-agent-itself) is off |
| `404` for the viewer, or they find no workspace | Their role in NyxID, and the [setting for organizations](../spec/integrations/nyxid.md#organization-membership) of the client that signed them in |
| `Guild still reached MongoDB` or `reached MongoDB again` | At least one replica was not cut off, or its open connections went on |
| `the agent works on without a lease` | `GUILD_VALKEY_COPIES` in the settings of Guild. It must be 0 |
| `please archive this by hand` | The named workspace or runtime is still active |
