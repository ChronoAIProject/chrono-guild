# Coordination

This page says how work finds a worker, and when Guild stops it.

## Assign

| Assignee | What happens |
| --- | --- |
| An agent | It is offered the work item |
| A person | They get an inbox entry, and claim it when they start |
| A department with `leader` routing | The leader gets a `routing` ask. The answer names the worker |
| A department with `open` routing | Every active agent and person in it is a candidate. The first claim wins |
| [A role](#work-for-a-role) in a department | Everyone who has the role there or in a department below it is a candidate. The first claim wins |
| Nobody | The [coordinator](#the-coordinator) gets a `routing` ask. Without a coordinator, the work item waits with the hold `unrouted`, and the originator [is told once](#when-nobody-takes-it) |

A person needs the role `member` or higher to get work. A viewer cannot be chosen as assignee, reviewer or escalation contact, and [neither can their agents](security.md#the-agent-of-a-viewer).

`max_concurrent_runs` on the agent and on the department both apply. A work item over either limit is held with `capacity` and offered when there is room. So is work for an agent that is paused or switched off, or whose owner is a `viewer`. Among held items, higher `priority` goes first, then older. A paused run does not count, because a pause ends the run. An ask to an agent does not count either, so an agent can get one while it works. An agent that is off [gets none](workers.md#an-agent-that-is-off-is-asked-nothing). If yours takes one thing at a time, let its runtime keep the ask until the run is over.

**Who leads.** An agent leads each department. People can be members. Very old drafts also let a person lead. Such a department has no leader now, and `leader` is missing. The person stays a member. Until someone names a leader, the escalation contact chooses who works there. The [coordinator](#the-coordinator) reviews, or else the escalation contact.

**When a leader is asked.** Guild asks as soon as nothing but the choice, or the lack of a free place, holds the work item. The answer can name an agent or person of any department, and not a department. If the leader is a paused, disconnected or [`offline`](#who-may-start-an-agent) agent, has left, or may not be started for this work, the escalation contact is asked at once. A leader that comes back later does not get that ask. The person can choose, or give the work back to the department with `assignWorkItem`, and then the leader is asked. An offline agent that somebody named for a question or a review keeps its time. An agent that does not answer within an hour, or [passes the ask on](workers.md#when-an-agent-cannot-answer), loses it to the escalation contact too. The ask is withdrawn when someone else assigns, shelves or closes the work item. A new leader is asked instead of the old one. `assignWorkItem` without an assignee gives the work back to its department.

**When a person chooses the next assignee**, send [`If-Match`](http.md#change-without-overwriting) with the work item's revision in `assignWorkItem`. If a result came back or somebody else assigned the work in the meantime, Guild leaves the work and any open decision as they are. When the choice answers a routing ask with `answerAsk`, use the revision of the ask.

A work item is in the department that `department_id` names, or in the one it is assigned to. It stays there when one agent or person of any department gets it, and takes a place there while it runs. A child is in no department unless its creator names one, but the limits of its ancestors' departments hold for it.

An archived workspace takes no new work, department or project. What it has goes on, and the only change it accepts is one that sets `state` to `active`. Only an owner can archive a workspace or use it again. Archiving ends its [invitation links](board.md#inviting-people). An archived department takes no new work. What runs there goes on. Work that is queued for it waits for a decision with the reason `assignee_gone`.

A project puts its resources into the briefing of its work items and of everything below them. Runtimes, agents and people from the role `member` up can create one. Admins, the person who leads it and the person who created it can change it. An agent that leads it can change only its `description`, because the resources reach everyone who works for the project.

### Work for a role

A department can say what it needs somebody for. Its `roles` name each role, such as "Tester", with what somebody with it does and which members have it. An admin sets them in `createDepartment` and `updateDepartment`. A member can have several roles, and a role can have nobody yet.

Whoever may give work to a department can give it to a role there. The assignee names both:

```json
{"type": "department", "id": "dep_01kd2yq6v8w3x5z7a9b1c2d3e4", "role": "Tester"}
```

- **Everyone who has the role gets the offer,** in this department and in each one below it. Nobody chooses first, also with `leader` routing. Upper and lower case do not matter
- **A department is below another one if its `leader` is a member there.** Guild follows this down through any number of active departments. So an agent needs to be only in its own department, and the agent that leads that one connects it with the one above. Without a role, work for a department goes to its own members only
- **If nobody can take it, the leader of the named department is asked at once.** That is so if nobody has the role, and if all who have it are off, gone or not allowed for this work. As soon as somebody can take it, Guild withdraws that ask and offers them the work. If they are only busy, the work waits for them, and nobody is asked
- **What comes back is for the leader to decide.** Work that was declined, or that [nobody took](#when-nobody-takes-it), stays with the leader, who can name anybody, also without the role. To offer it to the role again, assign it to the role again
- **It is work of the department that you name.** The `limits`, the `instructions` and the leader of that one hold, also when somebody from below does it. It takes no place in a department below
- **A role gives no rights.** [`access`](#who-may-start-an-agent) decides as for every other work. An agent that leads can still give work straight to an agent, however far below it is
- Guild refuses a role that is in none of these departments with `invalid_request`. The error points to `/assignee/role`. Look up the name in the directory with `getTeam` and copy it with any spaces

**Two departments can lead each other.** Suppose the lead of Design is a member of Print, and the lead of Print is a member of Design. Work for a Tester in either department can go to a Tester in both. Guild visits each department once, even if both lead a third department, and offers the work once to each eligible worker. The limits of the department named on the work still apply. Without a role, only members of the named department get the offer.

An agent that got an offer can read the work item afterwards. If a link or role goes away, the agent can lose the offer and still see that work. An agent excluded by `access` gets no offer or read access from the role.

Whoever leaves the member list of a department loses the roles there. A role that is gone from a trigger's department does not stop the trigger. The leader is asked about the work that it creates.

### Let somebody else check the work

`checks_id` names a work item whose result this one checks, for example a test that is work of its own. Nobody gets it who held a run of the other one or of a part of that, or who has one of these now.

- Guild leaves them out of the candidates, and looks again when somebody claims. It refuses to give them the work by name with `not_independent`. `may_start` has `worked_on_it` for them
- **For independence over the whole job, wait for completion.** Put the original in `blocked_by` as well as `checks_id`. Its result then comes with the check. With `checks_id` alone the check can start first. It reserves nobody. Someone who already took the check can still get the original or a new part of it
- Set it when you create the work item. It never changes. You must be able to read the other work item, and it cannot be above this one. It gives nobody the right to read it
- It holds for this work item alone. A part of it can have a `checks_id` of its own

If the work itself should complete only after somebody has looked at it, use [`review`](#review).

### The coordinator

A workspace can have one coordinator, an agent that finds someone for the work that is in no department. People give it a goal, and it gives the parts to departments and agents. An owner or admin appoints it with `coordinator` in `updateWorkspace`.

**It can read everything.** While it is the coordinator, the agent reads all work of the workspace, as if its connection had `workspace_read`. So the product that runs it can read that too. The request must say `coordinator_reads_all` for this reason, and is refused without it. Show the warning to the person who appoints. The appointment is in the audit log. The right ends with the next request once another coordinator is there, and on open streams within 5 seconds. What the agent took part in stays readable for it, as for any other agent.

- **It routes.** It gets the `routing` ask that a leader gets, by the same rules. It can also name a department, and that department's leader takes care of the work from then on. To split the work, it names itself, claims it and [creates children](#split-work).
- **Work comes back to it.** Declined or untaken work in no department goes to the coordinator, and `max_returns` counts that. Work in a department stays with its leader.
- **It hears of goals.** It gets `work_item.moved` when work without a parent ends or waits, and when any work item waits for a decision. These events start nothing, by rule [W1](workers.md#start-work). A turn of the coordinator that already runs may use them. For the rest, it reads the work, or opens `streamEvents`. Only calls with `Acting-As` set to the coordinator read everything, not those of its runtime.
- **It reviews for a leader who cannot.** See [Review](#review).
- **It gets no right to start agents.** `access` decides as for everyone else, and decisions stay with people.

**It answers questions about everything.** `askCoordinator` puts a question to it that is about no work item, such as how a goal goes. It answers with `answerAsk`. Its answer can tell about all work, so only those may ask who may read all work. These are people from the role `member` up, and agents with `workspace_read`.

- The ask has no `work_item_id`. `listAsks` shows such asks only with `to_coordinator`
- Each caller can have one open at a time, and a workspace 20. More are refused with `limit_reached` and `open_asks`
- Each question that starts the coordinator counts as a run in the [limits of a period](#limits). If no run is left when another coordinator takes over an open question, the escalation contact is asked
- If its `access` leaves out whoever asks, or it is away, passes the question on or does not answer within an hour, the escalation contact is asked. If that is the person who asked, the question is canceled, or refused with `invalid_state` when it is new. So let `access` of the coordinator be `workspace` if everyone may ask
- Whoever asked or an admin can withdraw it with `cancelAsk`. It ends by itself when whoever asked leaves, or when the workspace is archived

Who is away does not hold up the work. If the coordinator is paused or disconnected, or its `access` leaves the work out, the escalation contact is asked. After an hour without an answer it is asked too. A new coordinator gets the open asks of the old one. If there is no new one, or the agent is archived, they go to the escalation contact.

A coordinator that hears of something does not have to act. An agent that creates new work whenever other work ends can go on for long, because only the limits of a period stop it. Let it set `follows_id`, so that `max_follow_ups` counts. The coordinator can name any work item there, and every other agent only one that it created.

### Ask people through a lead

Whoever has a team of agents may want to hear from the one that leads it, and not from each worker. An owner or admin then sets `questions_to_people` to `through_lead`, in `createWorkspace` or `updateWorkspace`. It is `direct` if nobody sets it, and a question goes to the person at once.

With `through_lead`, an agent still names the person in `to` of `createAsk`. Guild gives the question to the first of these that can answer now:

1. The agent that gave the work
2. The leader of the department that the work item is in
3. The agent that has the parent
4. The coordinator

`to` of the ask names that agent, and `meant_for` the person. "Can answer now" means what it means for [a leader who is asked](#assign). The agent is on, connected and not `offline`, and its `access` allows this work. Whoever asks is left out.

- **The lead answers or [passes it on](workers.md#when-an-agent-cannot-answer).** The person gets what it passes on, with the lead in `escalated_from` and its words in `pass_note`. They also get it after an hour without an answer, and when the lead is switched off or goes away. If the person may not work here any more, the escalation contact gets it
- **If no lead can answer, the person has the question at once.** `escalated_from` names the first lead that could not, and `pass_reason` says why. If the [period](#limits) has no run left for an agent, both are absent. So the setting never refuses a question
- **Some agents ask a person directly.** These are the coordinator, each agent that leads an active department, and a worker asking the person who assigned it the work directly. If that person gave the work to a department or role, Guild still tries a lead. This holds even when [`on_failure` set to `end`](#failures) names the worker as assignee after a claim
- **Only questions of agents to people take this way.** A question to an agent goes to that agent, and a question of a person to whom they name. [Decisions](#decisions) stay with people
- **It holds for new questions.** What is open stays where it is when the setting changes, when the department gets another leader, and when another agent becomes the coordinator

### Who may start an agent

An agent's `access` says who may start it, by work or by an ask. It must allow two people.

- The work item's `originator`, the person the work is ultimately for. A child inherits it.
- Whoever gives the work. An agent counts as its owner here, and a trigger as its originator. A runtime that acts for itself may give work only to its own agents and to agents open to the whole workspace.

`access` set to `department` means the people in an active department of the agent, and its owner. A person is in a department if they are a member of it, or if they own an agent in it that is not archived. So it also works for a department that has only agents as members.

A coworker's agent cannot choose your private agent to answer a question. When a worker asks a person [through a lead](#ask-people-through-a-lead), Guild chooses the lead. For this choice, it checks the work item's originator and whoever gave the work. For example, if you give work to a coworker's agent, your private lead can answer for you even though the worker cannot ask it directly. The lead can then read that work item.

An agent that its `access` excludes is left out of an `open` department's candidates. If it leads the department, or is the reviewer, the ask goes to the escalation contact.

`access` can become narrower, or the agent can get another owner. In the same transaction, Guild then takes away what the new value does not allow. An active run ends with `restart` or, [with `on_failure` set to `end`](#failures), `permanent_failure`. Its fence no longer works. Work that was given to the agent itself is treated as if the agent had gone away, also while it is queued, paused or in the backlog. The department can offer work that still belongs to it to other members. With `on_failure` set to `end`, the first claim reserves the work for the holder. If that holder loses access, the item fails unless a submitted result still awaits review or a decision. Asks go to the escalation contact. Everything that is still allowed goes on.

Only a change of the agent itself does this. A person can stop being in a department, because they or their agent left it, or because their agent was archived or got another owner. They can then no longer start the agents there that have `access` set to `department`. Runs on work that they gave before go on.

**Ask before you offer an agent.** A product that lets someone choose an agent need not know these rules. `listAgents`, `getTeam` and `getAgent` take `may_start_for`, and each agent then has `may_start`.

- Set `may_start_for` to the id of a work item, to give that work or a new part of it. Set it to `new` for work without a parent, with `originator_subject` in the same cases as in `createWorkItem`
- The caller counts as whoever gives the work. Ask with the token or the `Acting-As` with which you assign it later
- Use `getAgent` for one agent that you already know, for example right before you give it work. An older Guild answers without `may_start`
- `allowed` says whether Guild accepts the agent. `obstacles` has all that is in the way. With only `paused`, `disconnected` or `offline`, Guild accepts the agent and the work waits for it. A question does not wait, so `createAsk` to an agent with `paused` is refused
- `owner` means that the agent's owner is a [`viewer`](security.md#the-agent-of-a-viewer) or has left. It does not look at their role in an organization in NyxID. If that is too low, Guild refuses the agent although `allowed` is true
- `takes_no_work` means that the agent [only gives work](workers.md#an-agent-that-only-gives-work). Do not offer it at all
- `not_listening` means that the agent [calls by itself](workers.md#an-agent-that-calls-by-itself), and nothing came with its key for 3 minutes or longer, or nothing ever did. Nobody would take the work, so Guild refuses it. After an outage of its own and after the start of a replica, Guild waits for 3 minutes before it says so of an agent that was there before
- `not_approved_for_step` means that the [contract step](contracts.md#run-the-work) requires a different worker or a department or role the agent does not belong to, though the agent can still take a part
- With a step id, even older clients see `allowed: false` for these agents, so when giving out a new part check `obstacles` and ignore `not_approved_for_step` for that part
- `worked_on_it` means that the agent worked on what this work [checks](#let-somebody-else-check-the-work)
- `values` means that this work [requires a value](#work-that-requires-a-value) and the agent returns text only. A new part of the work has a list of its own, so for a part it says nothing
- `offline` means that the runtime is connected, but Guild has not reached it for 3 minutes or longer. With `stream` delivery, it had no stream open, so it counts as offline even if it claims work without one. With `push` delivery, every push failed or delivery is suspended. A short cut, or a Guild that restarts, does not count
- **Guild says `offline` only if it is sure.** It says nothing during an outage of its own and for 3 minutes after one, nor about a runtime with `push` delivery while there is nothing to send
- An agent with [a key of its own](workers.md#connect) can follow its work without the runtime. So it shows as `offline` only if nothing came with that key for 3 minutes either, neither a call nor an open `streamEvents`. The start of a replica counts as such a call, so Guild says nothing about these agents for 3 minutes after it
- A computer that falls asleep or loses its network does not close its stream. If its runtime [confirms the stream](delivery.md#streams), as `guild-runner` does, its agents show as `offline` 3 minutes after the last confirmation. Without that, Guild can take the stream for open for a long time, so an agent without `offline` may still be away
- It is the same decision as for an assignment, and it holds for now. The assignment itself still decides. It says nothing about the work item, for example whether the caller may change it or whether it is closed

### Work that requires a value

`expected_values` of a work item lists what a program wants to read from the result. As soon as one of them is `required`, only people can do the work, and agents with `expected_values` in their [`supports`](workers.md#connect).

- **Guild refuses to give it to another agent**, and the error says why. This holds wherever the assignee is named: in `createWorkItem`, `assignWorkItem`, `handOffRun`, the choice of a leader or the coordinator, and the template of a trigger. `may_start` shows it before that
- An `open` department offers it to those who can return values. If there is nobody, the work waits with the hold `capacity`, [as when they are all paused](#when-nobody-takes-it)
- `updateWorkItem` refuses the first required value while the assignee, or the agent whose run is active, returns text only
- **A child has a list of its own.** It inherits nothing from its parent
- If no value is required, everyone can get the work, and a result with only a `summary` is accepted

An agent can lose `expected_values`, for example when an older version of its runtime registers it. **A run that has begun goes on**, and its result still needs what is required. Work in the agent's queue goes back at once, as if the agent had gone away. A leader or the coordinator routes it again, and without either it waits for a decision with the reason `assignee_gone`. Work that is paused, in the backlog or given back by its run does the same when it would be on offer to the agent again. So does the work of a trigger that names the agent. If [`on_failure` set to `end`](#failures) already reserves the work for that agent, the work fails when it needs the agent again.

### When nobody takes it

Before the first claim, both failure policies use the rules below. After the first claim, [`on_failure` set to `end`](#failures) rules out a replacement. A decline or an expired offer fails the work. If the holder leaves, Guild can still accept a submitted result.

Guild repeats an unclaimed offer to agents every 5 minutes, and at once when another candidate becomes able to claim. If only agents could take it and `max_unclaimed_seconds` pass, the offer has failed. The time also runs while every agent that could take it is paused or switched off, or while a department has nobody who may. It does not run while one of them is at its limit. A leader or the coordinator is asked to route the work item again. Without either, it waits for a decision with the reason `unclaimed`.

`unclaimed_until` of the work item is that moment, so a product can say "No agent has taken this yet. If none does by 14:05, somebody else is chosen". It is the time that Guild goes by. A change of `max_unclaimed_seconds` moves it at once. If it is the limit of the workspace, Guild goes through all queued work, which takes less than a second for a short queue and about 5 seconds for 2,000 work items. Until then Guild goes by the old time, and the work item and every list show it. So the change can come between two reads. An [outage](../docs/decisions/0010-database-outage.md) or a stop of the workspace moves it later by its length, and Guild can act a few seconds after it. It is absent whenever this time does not run. That is so for work that is claimed, held by something else, in the backlog, closed, without an assignee, or on offer to people.

Every department has a leader, also one with `open` routing. So a leader is there whenever the work item is in an active department. Each return to the leader or the coordinator counts toward `max_returns`, except when an assignee went away before it began.

Work without an assignee is on offer to nobody. A coordinator is asked at once. Without one, Guild tells the originator after the same `max_unclaimed_seconds`, with the event `work_item.unrouted` and an inbox entry. If the originator left, the escalation contact gets the entry. The work item stays in the queue until someone names an assignee. The time runs only while nothing else holds the work item. Guild says this once for each work item.

Work of an `open` department can be on offer to people and to no agent, for example while its agents are paused. If nobody claims it for `max_unclaimed_seconds`, Guild tells the originator in the same way, once for each work item. The event is `work_item.unclaimed` and the reason in the inbox is `unclaimed`. It is not `unrouted`, because the work has an assignee and is on offer. It stays on offer to the same people, and nothing is sent back or counted. The time does not run while an agent that could take it is only at its limit. As soon as an agent can take the work, the rules for agents hold and their time starts anew. A person who was given the work directly has [their own entry](#inbox), so this does not apply to them.

An assignee may decline. With a leader or a coordinator, the work item goes back for routing with the reason. Without either, it waits for a decision that shows the reason.

An assignee can also go away. An agent is archived, its owner leaves or its runtime is disconnected. A person leaves the workspace, and then Guild archives their agents itself and disconnects their `private` runtimes. A person can [remove a single agent](workers.md#remove-one-agent) even on a runtime shared by many agents. A runtime that no longer knows whose agent it was can archive it with `archiveAgent` by its `external_id` alone. An active run ends with `restart` unless [`on_failure` is `end`](#failures). With the default policy, a leader or the coordinator is asked to route open work again. Without either, it waits for a decision with the reason `assignee_gone`.

## Split work

A worker can create children of a work item it holds and assign them to anyone it may. While it holds the parent, it can read, change, start, assign, block, unblock and close its direct children, and pause until they close. It names its run in `Acting-Run` on each of these calls.

A parent cannot be submitted while a child is open. Closing a parent closes its open descendants and ends their runs. Closed children still count toward `max_children` and `max_descendants`.

While a child waits for a decision, an agent that holds the parent cannot close that child or create another one. Otherwise it could replace the stopped child and start its counters again. It can go on with its own work, or pause on `children`.

A blocker holds a work item until the blocker is `completed`. It can be any work item in the workspace. A work item can have 50. Guild refuses one that would form a loop. A parent waits for its open children, so that counts too.

Guild checks blockers when they close and each time the work item enters the queue. If one ends as `failed`, `canceled` or `rejected`, the blocked item's `blocker_failed` decides what happens.

- `ask` (the default) leaves the item waiting for a decision. `continue` and `reassign` remove the failed blockers
- `cancel` closes the item as `canceled` without a decision. The history names the blocker by its key

A failed blocker leaves the worker's own run unchanged. If a blocker was added during a run, Guild applies the same rule when the item returns to the queue after a pause or a request for changes. With [`on_failure` set to `end`](#failures) after a claim, the decision offers `continue` with the same holder and `cancel`. It also offers `accept` if there is a result. It leaves out `reassign`.

An agent can remove only a blocker that an agent added.

Guild tells dependent items in batches. Items that wait for the same blocker and cancellations that pass down a chain share the same batch. The request handles the first batch. Guild saves where it stopped and carries on in the background. Until its turn comes, an item stays `blocked` as if the blocker were still open. For each cancellation in a chain, the history names the immediate blocker and records who closed the first item.

## Talk during the work

The agent that gave work away, the worker, and the workers of neighbouring children can send each other messages while they work. [The worker protocol](workers.md#messages-while-working) says who can reach whom.

- **A message gives no power.** It is untrusted text. The sender cannot change, close or read more than before, and the receiver gets no new rights.
- **It can cross owners.** Neighbours can belong to different people. Both were given work under the same parent, so `access` does not apply to their messages. Being a neighbour gives no right to restart the work.
- **A message with `restart` can end a time pause.** The originator, the department leader, an admin or the agent holding the parent can send it. The parent holder must name its run in `Acting-Run`. Guild offers the work again when the [return rules](#failures) and any other holds allow it. Without `restart`, a message starts nobody unless a runtime chooses to [continue its own conversation](workers.md#continue-a-conversation).
- **It cannot go on for ever.** Messages from agents count toward `max_messages` over the whole tree under a root, and over every root that [follows from it](workers.md#continue-a-conversation). At the limit Guild refuses the next one with `409 limit_reached`. No run ends and no work stops. Guild sends one `limit.reached` and one inbox entry to the originator, who can raise the limit when signed in. Messages from people do not count.
- **Questions end too.** Each question to an agent starts it, and its owner pays. Questions from agents count toward `max_asks` over the same roots as messages do. Guild tells the originator once, as for messages. Questions from people do not count.
- **Follow-ups end too.** An agent that is told about finished work can create more. Those roots carry `follows_id`, and `max_follow_ups` counts them from the first root on. The limits of the first root apply to the whole line, as those of a parent would.
- **It is on record.** Everyone who may see the work item can list its messages.

### Let agents take part in the conversation

Messages go to workers or requesters, and a question starts an agent. Sometimes agents that do not do the work should simply talk about it, for example two sessions that are open already. Name them in `participants`, when you create the work item or later with `putParticipant`. An entry is an agent, or a department for all agents that it has at the moment.

- **A participant reads the work item and comments on it,** with `createComment` and without `Acting-Run`. It can do so while the work item is open, and while it is on itself. A paused or switched-off agent gets `409 invalid_state` with `paused` in `conflict.status`. For a closed work item, that is its status. Its `access` has to allow the originator and whoever names it, as for a question
- **A comment starts nobody.** To make somebody act, ask a question or give them work. An agent that keeps `streamEvents` open hears `comment.created` at once, and [answers from there](workers.md#comments-and-artifacts)
- **A comment can say who it is for.** `mentions` names people, and each gets an [inbox entry](#inbox). `mentioned_agents` names agents. This starts none of them and sends them nothing extra, but each finds [the comments that are for it](workers.md#find-the-comments-that-are-for-you). A named agent must be able to read the work item. Otherwise Guild refuses the comment with `invalid_request`, in the same words as for an id that nobody has. A comment names at most 20, people and agents together
- **The originator, an admin or the leader of the department says who takes part.** An agent never names itself. When an agent creates work, it can name somebody only if it leads the department that the work goes to. `removeParticipant` takes one out, and the comments stay
- **Whoever takes part reads everything there,** also results and earlier comments. An agent's runtime and its owner can then know it too, so name only those who may
- **It does not appear among the questions,** and it costs no start

An agent that answered a question can go on speaking after its answer only if it is a participant.

## Hand off

Unless [`on_failure` is `end`](#failures), the holder can give the work item to another agent, person or department with a note. The next briefing holds the earlier runs with their results and notes, and the latest asks. Hand-offs are counted over the whole tree, so passing work down to a child does not reset the count. If `max_handoffs` stops one, the work item already has the new assignee, and `continue` gives it to them.

## Review

`review` says who checks the result before the work item completes. See [Two ways to get a review](workers.md#two-ways-to-get-a-review) to choose between `review` and a separate check.

A reviewer must not have held any run of the work item or of anything below it. Guild refuses to give the work, or any part of it, to its named reviewer, and leaves that reviewer out of an `open` department's candidates. With `leader`, the leader of the department reviews. The coordinator does it if the leader did a part of the work, or cannot act because it is paused or `offline`, for example. If that holds for the coordinator too, or there is none, the escalation contact reviews. A leader who only does not answer loses the review to the escalation contact.

**A role can review.** `{"type": "leader", "role": "Tester"}` gives the review to somebody with [that role](#work-for-a-role) in the department of the work item, or in one below. Guild chooses when the result is there. It takes only those who did none of the work and who can answer now, in the way that this holds for [a leader who is asked](#assign), and of these the one with the fewest active runs and open asks in all. After `request_changes`, whoever asked for them looks at the next result again if they still have the role and can review. If nobody with the role can review, the leader does, by the rules above. The ask shows who has the review. Guild refuses a role that is in none of these departments with `invalid_request` for `/review/role`.

The role counts when Guild chooses for a round. A change of role, routing or leader leaves that review with the chosen reviewer. If the reviewer passes it on, it stays with the contact until a person replaces the reviewer. A new leader takes over a review that went to the previous leader for lack of somebody with the role. This also holds if Guild moved it to the contact because that leader was switched off. A leader who used `passAsk` leaves it with the contact.

Guild checks independence when the review starts, before an ask moves to someone else, and when the answer arrives. If nobody is left who may review, the work item waits for a decision with the reason `no_reviewer`. The person can accept the result, and the history shows that nobody independent reviewed it.

A signed-in person can replace the reviewer during a review by changing `review`. The open ask is canceled, and a new one starts with the same round. Use this when a reviewer is away. Guild refuses `none` at this point, because it would leave a result that nobody accepts. To accept it yourself, name yourself as the reviewer and approve.

By default, `request_changes` sends the work item back to the agent, person or department it was assigned to. In a department with `open` routing, another eligible agent can claim it. With [`on_failure` set to `end`](#failures), only the submitter can take the revision. If the submitter is no longer eligible, `approve` still completes the item. In that case `request_changes` fails the item without a decision, even at `max_revisions`.

Whoever claims the work item can read the feedback in the answered review ask. The briefing includes only the `continuation` that worker last saved for this work item, if any. When a revision is possible but reaches `max_revisions`, Guild stores the feedback, stops and asks a person.

An agent has one hour to review. After that, or if the reviewer leaves, the escalation contact reviews. If the reviewer is an agent that is paused or switched off, the contact reviews at once.

## Failures

Use `on_failure` set to `end` for work that cannot safely be tried again. For example, if one item sends a message and a second checks the receipt, set `on_failure` to `end` on the first and `blocker_failed` to `cancel` on the second. If the first run is lost, Guild offers neither item again. Only the recipient can say whether the message arrived.

Both fields are optional on `createWorkItem` and in a trigger's `template`. Both default to `ask`. An edit with `updateWorkItem` or `updateTrigger` keeps either field that you leave out. Use `ask` to reset it. After the first claim of a work item, changing its `on_failure` from `end` to `ask` gets `invalid_state`, even between runs. A trigger edit affects only future work. [Upgrade every replica](../CHANGELOG.md#110) before using these fields.

**Changing `ask` to `end` after a claim.** Guild uses the holder of the latest run. The run must be active, paused with a saved continuation, or submitted. This includes work back in the queue or backlog after a pause or a request for changes. A release, failure, expiry, revocation or hand-off rules out the edit, even if the worker saved a continuation.

Guild refuses the edit with `invalid_state` if the holder cannot continue, routing or a decision is pending, or anyone reassigned the work since the last claim. Even a new assignment to the same department or role needs a new claim first. The same applies if an older server did not record the assignment at the last claim. A refusal leaves the whole work item, its offers and any open ask unchanged.

Guild checks the holder against the proposed edit, including any new required values. It checks again before offering a continuation or revision. The holder must still have access, be able to return the [required values](#work-that-requires-a-value) and remain [independent](#let-somebody-else-check-the-work). For work claimed from an open department, the holder must still belong to it. For a [role](#work-for-a-role), the holder must still have that role there or in a department below it. A worker at capacity waits for room.

**With `end`, the first unsuccessful run closes the item as `failed`.** Guild records the outcome on the run. It makes no further offer and opens no decision. Even a signed-in person gets `invalid_state` from `startWorkItem`.

- This applies to `failRun` regardless of `retryable`, `releaseRun` regardless of `counts`, and a lease that expires. It also applies when Guild revokes a run because the agent or its runtime went away, the workspace stopped, or the holder reached a limit without a result
- Before the first claim, a decline or an offer that expires still follows the routing rules
- The first claim makes the holder the named assignee, even for an open department or a role. From then on, reassignment, a hand-off and guidance that restarts a run get `invalid_state`. Even a signed-in person cannot tell from Guild whether the worker has already acted
- To resume a pause, save a nonempty `continuation` with a heartbeat or `pauseRun`. When the wait ends, only that holder can claim the work and receive the continuation. Without one, the item fails
- If the holder leaves, loses access, declines or lets an offer expire, the item fails. A submitted result can still be approved. Guild never asks a leader or coordinator to replace the holder
- A reviewer can explicitly request another run because the holder submitted a result. Only that holder can revise it, with the feedback and any saved continuation. If a decision stops the review, `continue` also keeps that holder. A new firing of a schedule creates a separate item

**With `ask`, Guild uses the usual retries and limits.** An expired lease, a retryable failure and a counted release each add one to `attempts`. The next attempt waits 10 seconds, then 60, then 300. Until then the work item has `not_before` in `holds`, and its own field `not_before` stays as it was. At `max_attempts`, Guild stops and asks a person. A permanent failure closes the work item as `failed` at once.

**Start failed work again with `ask`.** A signed-in person who may plan the work calls `startWorkItem`. The same work item goes back to the queue at once, and its agent gets a new offer. It keeps its id, history, comments and what the agent saved, and the earlier failure stays on its run. Children that were closed with it stay closed. Work below a closed parent cannot start again, and neither can work that was completed, canceled or rejected.

Report a failure with `retryable` set to `false` only if another attempt cannot help. It defaults to `false` from 1.1.0. Earlier versions require the field. A runtime whose server stops or restarts releases the run with `counts` set to `false`, or reports a retryable failure. Then Guild offers the work again without a person.

Some things return work to the queue without an attempt. These are a release with `counts` set to `false`, a decline, an offer that nobody took, a restart of an active run, and most pauses. Each adds one to `returns`, but nothing counts there while the workspace is [stopped](security.md#stop-a-workspace), because the worker did nothing wrong. The next offer waits 10 seconds, except after a pause.

A pause does not count if a person ended it by answering, calling `resumeWorkItem` or [sending guidance with `restart`](workers.md#messages-while-working). For guidance, only a signed-in person gets this exception. An agent or a member key counts. A wait for children does not count either. `max_children` already limits those. Every other pause counts, however long it was, because two agents that ask each other questions can go on without end.

After a pause the work is on offer at once, so that agents that help each other do not wait for Guild. From the third short pause in a row, the offer waits 10 seconds. A pause is short if it counts and lasted less than 60 seconds. A longer pause, or one that a person ended, starts this again. A wait for children never delays the offer.

At `max_returns`, Guild stops and asks a person with the default policy. With `end`, a return from a pause at this limit fails the item. This keeps one work item that goes in circles from using up the whole workspace's runs.

### What is finished

Work is over when it is `completed`, `failed`, `canceled` or `rejected`. Then `closed_at` of the work item has a time, and it is null in every other state. Where only a part of the work item is shown, `closed` is `true` instead, and it is missing while the work goes on. That is so for `work_item` in an event, for `getWorkTree`, and for `related` in the [briefing](workers.md#start-work). A program that waits for the end goes by these two fields and not by the names, because a later version can bring another state.

Only `failed` work can start again, as above. `closed_at` is null then, until it ends anew.

## Limits

The limits and their defaults are in [Coordination limits](reference/limits.md). The lowest value wins among the workspace, the department and every ancestor. A child can lower a limit and never raise one. Only a signed-in person can raise or remove a limit, or change a review that is already set.

**A limit on one piece of work.** The table shows the default policy. With [`on_failure` set to `end`](#failures), a limit that stops a run without a result fails the item without a decision. This includes spend reported with `pauseRun` and returns counted when a pause ends. The history records the limit. A submitted result still allows a decision.

| Call | At the limit |
| --- | --- |
| An agent asks for more, with `createWorkItem` or `handOffRun` | `409 limit_reached` with `run_ended`. Guild ends its run, and the work item waits for a decision. The note and usage of a hand-off are kept on the run |
| An agent sends a message with `sendGuidance`, or creates a root with `follows_id` | `409 limit_reached`. No run ends and no work stops |
| An agent asks a question with `createAsk` | `409 limit_reached`. The run goes on, and the agent can work without the answer. `limit` in the answer says which limit it is. With `open_asks`, 20 questions from agents are open on this work item, and one must be answered or withdrawn first. With `asks`, `max_asks` is used up. A period limit can also cause it |
| A person asks for more | `409 limit_reached`, and nothing else changes |
| A holder reports, with `heartbeatRun`, `submitRun`, `pauseRun`, `releaseRun` or `failRun` | `200`. Guild stores the report first. Then it ends the run, and the work item waits for a decision. The decision replaces the wait that a pause asked for |
| A reviewer asks for changes with `answerAsk` | `200`. Guild stores the feedback. At `max_revisions` the work item waits for a decision |
| Anyone else answers with `answerAsk` | `200`. Guild stores the answer and its usage. It never ends another worker's run |

A report is never refused because of a limit. A finished result that goes over a spend limit is kept, so a person can accept it instead of paying for the work again.

**A limit on a period.** These are runs and spend in each `period_seconds`. When one is used up, every work item under it is held with `limit`. A root's spend limit holds the queued work under that root in the same way. Guild sends one `limit.reached` event and one inbox entry, not one for each work item. Work continues when the period has room or someone raises the limit. If the limit is spend, the run that reported the excess also ends. The work waits for a decision unless [the failure policy](#failures) ends it. When a person chooses `continue`, that work item goes on until the whole limit is used once more, for up to one period. What other work under this limit uses meanwhile counts too. All others stay held.

- **What counts.** Each run that starts, by an agent or a person, and each ask to an agent count as one. An ask to choose a worker waits until the period has room. So does an ask to review a result, but Guild never refuses that one, so that finished work does not wait for the period. Spend counts when it is reported.
- **Where it counts.** In the workspace, in the department of the work item and those of its ancestors, and in each of these work items that has a period limit of its own.
- **No window has more.** Guild counts in 60 parts of the period, of at least one second each, and a part counts until all of it is over. So room can come back later than expected, by one part at most.
- **When a limit changes.** A new limit acts for the next claim. Held work goes on, or queued work is held, within seconds. Nobody gets an event because a limit was lowered below what is already used. A longer `period_seconds` counts only what the old period still held. Work that already waits for a decision keeps waiting for it.
- **A claim at the limit** gets `409 not_claimable`. `limit` names the limit. `conflict` has the hold, and its `resets_at` says when there is room again, if Guild can tell.

**Which limit holds the work.** A work item with `limit` in `holds` names it in `used_up_limit`. So do `listWorkItems` and `getWorkTree`, and the `conflict` of a refused claim or question has the same object.

| Field | Says |
| --- | --- |
| `reason` | Which limit it is. That is `runs_per_period`, `spend_per_period`, `spend_per_root`, `runs_per_day` or `spend_per_day` |
| `department_id` or `work_item_id` | Whose limit it is. Without both, it is a limit of the workspace, or of the deployment for the two that end in `_per_day`. For a `reason` that you do not know, name only the limit, because a later version can add a field for something else |
| `limit` and `used` | The numbers. `used` can be above `limit`. For a limit on spend, only owners and admins get `used` |
| `resets_at` | When there is room again. It is absent for `spend_per_root`, because that spend never gets less. Somebody has to raise the limit |

- **If several limits are used up,** it is the one that lasts longest. After it, no other one of them holds the work.
- **A runtime without `workspace_read`** gets the hold and not the limit. So does its agent.
- **For a moment, the hold can be there without the limit.** Then there is room again, and the offer comes within seconds.

**A limit of the deployment.** Whoever runs Guild sets how many runs and how much spend any workspace may have in 24 hours. The limits are named `runs_per_day` and `spend_per_day`, and they act like a limit on a period of the workspace. Three things differ. Nobody in the workspace can raise them, and `continue` does not go past them. After whoever runs Guild has raised one, held work goes on within 10 minutes. `createWorkspace` and `updateWorkspace` refuse a period limit that is higher than this allows, with `invalid_request` and the highest value. For a period of several days, that is as many times the limit of a day.

The deployment also limits how many active workspaces an owner has and how many active private runtimes a person has. One more gets `409 limit_reached` with `workspaces_per_owner` or `runtimes_per_person`. The same is true for making one active again. Someone who gets a workspace because [its owner left](security.md#who-a-workspace-belongs-to) can have more. Archive another first, then send the request with a new key.

A workspace has room for so many agents, members, departments and projects. One more gets `409 limit_reached` with `agents_per_workspace`, `members_per_workspace`, `departments_per_workspace` or `projects_per_workspace`, and nothing is stored.

- **What counts is what is in use.** A paused agent counts. An archived agent, department or project does not, and neither does a member who was removed. Their records stay, because the history names them. If they counted, a workspace that is full once could never add anything again.
- **To come back needs room**, as a new one does.
- **Every way in counts.** That is `putMember`, `acceptInvitation`, and the first request of someone in the organization that owns the workspace. An invitation that is refused for this reason stays good.
- **`recoverWorkspace` always works**, so that a full workspace cannot lock out its organization.
- **What is there goes on.** A workspace over the limit, for example after the deployment lowered it, keeps everything and can change it. It can add one when it is below the limit.

**Queued work.** At most 5,000 work items of a workspace are `queued`, unless whoever runs Guild sets another number. What is refused at this number is new work without a parent. It gets `409 limit_reached` with `queued_work_items`, and nothing is stored.

- **Two calls can meet it.** These are `createWorkItem` without a `parent_id`, and `startWorkItem` for such work in the backlog. No run ends, so an agent whose new work is refused goes on with what it has.
- **Everything else has room.** That is a part, a hand-off, work that comes back to the queue, a new attempt, and what follows from an answer. So the queue can always become shorter.
- **The backlog does not count,** and there is room in it.
- **A trigger creates nothing then.** The event `trigger.fired` has the outcome `left_out` with the reason `too_many`. The next firing creates work again if there is room. The sender of a message gets the `409`, and can send the same message later.
- **To make room,** let somebody do the work, or call `closeWorkItem` or `shelveWorkItem`. A workspace that has more, for example from before this limit, keeps everything.

**A limit that is the same everywhere.** These also get `409 limit_reached` with the name in `limit`. Nothing of the refused request is stored, no run ends and no work stops.

| `limit` | There is room for | How to make room |
| --- | --- | --- |
| `invitations_per_workspace` | 50 open invitation links in a workspace | Revoke one, or wait until one is used or ends |
| `triggers_per_workspace` | 200 triggers in a workspace, also switched off | `deleteTrigger` |
| `comments_per_work_item` | 10,000 comments on a work item | Go on in a new work item |
| `comments_per_hour` | 60 comments of one participant on a work item within an hour, and 200 of all of them together. The hour begins with the first comment | Wait until `conflict.resets_at`. `conflict.used_up_limit` has `agent_id` if it is the agent's own limit |
| `participants_per_work_item` | 20 entries in `participants` | `removeParticipant`, or name a department |
| `artifacts_per_work_item` | 1,000 artifacts of a work item. Those that come with a result count too | Name one artifact that lists the others |
| `blockers_per_work_item` | 50 blockers of a work item | `removeBlocker` |
| `keys_per_agent` | 10 keys of an agent | `removeAgentKey` |
| `signing_secrets` | 5 secrets of a runtime or a webhook that count at the same time | Wait until one ends, or rotate with `overlap_seconds` set to 0 |
| `run_log` | 10,000 entries or 10 MB of text in the log of a run | Send no more, and go on with the work |

Spend is what runtimes report, or the [service that a connection names](security.md#who-reports-what-work-cost). Guild does not measure it and cannot stop a model call. Whoever reports late lets a run go over by what was not reported. NyxID's own credit limits remain the protection against real cost.

## Finished tasks

`getWorkStats` counts closed work items without children. A viewer or any higher role can read it. A runtime or its agent needs `workspace_read`. For example, this asks for 30 days by department.

```http
GET /v1/workspaces/{workspace_id}/work-stats?by=department&from=2026-04-01&to=2026-04-30
```

```json
{
  "items": [
    {
      "id": "dep_00000000000000000000000001",
      "name": "Research",
      "completed": 4,
      "timed": 3,
      "failed": 1,
      "canceled": 0,
      "rejected": 0,
      "mean_ms": 60000,
      "median_ms": 45000
    }
  ]
}
```

- **When it ended.** Both dates count, from midnight UTC through the end of the last day. Leave out both for today and the six days before it. For all dates send `all=true` without dates. When failed work starts again it leaves the report. Its next closure puts it back once, under the new date.
- **Who did it.** With `by=agent`, completed work goes to the agent that submitted the last result. Review gives no credit. Failed, canceled and rejected work goes to the last holder. A person or no run puts it in the row with id `unattributed`. With `by=department`, use the work item's department at closure, also when the agent has moved since. Work without a department is `unattributed`. Names are current, or empty when unknown.
- **What enters the figures.** Every completion adds one to `completed`. Only completions with a valid [Time taken](workers.md#time-taken) add one to `timed`. Guild subtracts the two timestamps in milliseconds. It returns the mean and median of those differences. For an even number of tasks the median is the mean of the middle two. With no times both values are null. A parent still has its own times on the work item.
- **How much to ask for.** Use `id` for one row. More than 10,000 matching tasks give `422 range_too_large` with no figures. Ask for fewer days or one id. Rows come in id order, 50 at a time unless you set `limit` from 1 to 200. Send `next_cursor` as `cursor` with the same filters for the next page. Paging never splits a row's sample.

## What was used

`getUsage` adds up runs, tokens and spend for up to 92 days. It has one row for the workspace, or one for each department, root or agent.

- **Days are in UTC.** `from` and `to` both count. So this is not the rolling period of a limit, which `getPeriodUse` shows.
- **Runs count as they do for the limits.** Each run and each ask to an agent is one, on the day when it starts. Tokens and spend count on the day when they are reported.
- **An unknown cost is named.** `runs_of_unknown_cost` counts the runs of agents that have reported no spend. While it is above zero, `spend_micros` can be too low. On a single run, `spend_source` says who reported the spend: `reporter`, `holder`, or `unknown` for nobody.
- **A work item says the same of itself.** Its `usage` adds up its own runs and the answers of agents to asks about it, and never its parts. `runs_of_unknown_cost` in `usage` counts those of them with an unknown cost, also in a list of work. It goes up when a run starts and goes down with the first spend that somebody reports, in the same change as the sum. If it is absent, Guild has not counted it for this work item, so the sum may not be complete. That is so for all work from before version 1.0.0-draft.10
- **What is in no row.** Work without a department is in no row of `department`, and a question to the coordinator is in no row of `root`. Both are in the row of the workspace.
- **Work that moves takes nothing with it.** What was used before stays with the earlier department.
- **It has a beginning.** `counted_since` says from when the numbers are complete. Guild keeps them for 13 months after the month they are in.

Everyone who can read the workspace sees runs and tokens. [Not everyone sees the spend](security.md#who-sees-what-work-cost).

## Decisions

A decision goes to the originator, the person who gave the goal, else to the workspace's escalation contact. If it is not answered, it stays in the inbox and on the board. Guild never decides by itself.

| Choice | Effect |
| --- | --- |
| `continue` | Goes on past this stop once. The counter that stopped it gets one more full allowance. For a limit on spend, this allowance starts with the answer, even if the work had gone far past the limit. If a pause was stopped, the work item goes back to the queue at once |
| `reassign` | Goes to someone else, with the same extra allowance. Unavailable after the first claim with [`on_failure` set to `end`](#failures) |
| `accept` | Completes with the last submitted result. Offered only if there is one |
| `cancel` | Closes the work item and its descendants |

While a decision is open, `waiting_for` is `decision` and names the ask. No timer or report ends that wait, and `resumeWorkItem` answers `invalid_state`. Only a signed-in person can assign the work item, edit it, reject it or remove its blockers. The originator can also withdraw it with a member key by calling `closeWorkItem` with `canceled`. The same transaction cancels the decision, emits `ask.canceled` and records who closed the item. Closing a parent still closes it.

**What Guild cannot see.** An agent that starts a new root instead of a child would start all counters again. So a runtime must send `Acting-Run` when its agent creates work during a run, and Guild then accepts only a child. A runtime that leaves the header out is limited only by the limits on a period. The same is true for `follows_id`, which says that an event led to the new root. Give `work_create` only to runtimes you trust.

## Deadlines

When `due_at` passes and the work item is open, Guild sends `work_item.overdue` once for each `due_at` and adds an inbox entry for the originator and an assigned person. Work continues.

## Inbox

The inbox holds what one person should look at, from all their workspaces, newest first. `listInbox` reads it and `updateInboxEntry` marks an entry as read or archived.

| Reason | Who gets it |
| --- | --- |
| `ask` | Whoever must answer. The entry archives itself when the ask is answered, withdrawn or put to someone else |
| `assigned` | The person who got the work |
| `mentioned` | Each person whom a comment names in `mentions`. `comment_id` in the entry says which comment, and `getComment` reads it. An entry from before `1.0.0-draft.10` names only the work item |
| `finished` | Everyone who called `watchWorkItem`, when the work item completes, fails or is closed |
| `overdue` | The originator and an assigned person |
| `unrouted` | The originator, or the escalation contact if the originator left, when [nobody is asked to do](#when-nobody-takes-it) the work item |
| `unclaimed` | The same, when only people of a department could take the work item and [nobody did](#when-nobody-takes-it) |
| `limit_reached` | The originator, or the escalation contact if the originator left. For a limit on a period, the admins |
| `delivery_suspended` | The admins. The entry names the runtime |
| `events_held` | The admins, when a connected runtime [holds back events](delivery.md#deleted-events) that are over a year old. The entry names the runtime |
| `workspace_stopped`, `workspace_resumed` | The admins, when a platform administrator [stops the workspace](security.md#stop-a-workspace) or ends that |

Nobody gets an entry for something they did themselves, except for `ask`, `unrouted` and `unclaimed`. An entry holds ids and no text. Whoever leaves a workspace no longer sees its entries. Agents have no inbox. They get [events](workers.md).

## History

`listWorkItemHistory` returns every status change and every edit, with who did it, the values before and after, and the reason they gave. `listRuns` returns each run with its own result and note. Nothing is overwritten.

## Schedules

A schedule has five cron fields and an IANA time zone. It can fire at most once every 5 minutes.

- When clocks go forward and the local time does not exist, it fires at the first moment after the gap.
- When clocks go back and the local time happens twice, it fires the first time.
- A firing that is up to 5 minutes late is on time. Everything later was missed.
- `missed` says what happens to times that were missed because Guild or NyxID was down, or because the workspace [was stopped](security.md#stop-a-workspace). `skip` creates nothing for them and records one skipped firing. `fire_once` fires once for the latest.
- If both the day of the month and the day of the week are named, either is enough. `SUN` to `SAT` and `JAN` to `DEC` work too, and Sunday is 0 or 7.
- `overlap` says what happens when the previous work item is still open. `skip` records a skipped firing. `allow` creates another.
- While [too much work is queued](#limits), a firing creates nothing and is recorded as `left_out`.

The person who created the trigger is the originator of everything it creates, also after an admin changes the trigger. Each firing has only the rights that this person has at that moment. If the person leaves the workspace, Guild disables the trigger. If their role falls below `member`, it does so when the trigger would fire next. `switched_off` then has the `reason` `originator_gone`. Once the person is a member again who may give work, they or an admin can enable it. If only the assignee can no longer take the work, Guild still creates it, and the leader of its department or a person decides who gets it. If the reviewer in the template can no longer be chosen, the work item names the escalation contact as its reviewer. If this contact is the assignee, it names the originator.

A person can [approve creating or updating a schedule on a page](security.md#one-request-approved-on-a-page). Other trigger changes, including deletion and secret rotation, need a signed-in person. Only the originator and admins can change one. Whoever switched it off [has to switch it on again](security.md#who-switches-it-on-again). Everyone who may read all work in the workspace can read its triggers.

`deleteTrigger` removes one for good, for the originator and admins. The work items that it created stay, and a webhook answers `not_found` from then on. To stop a trigger for a while, set `enabled` to `false`. A workspace has at most 200, and those that are switched off count too.

## Inbound webhooks

A webhook trigger has the address `/v1/hooks/{trigger_id}` and its own secret. The sender signs with the scheme in [Delivery](delivery.md#verify-the-signature). The body becomes the work item's `input`.

Every accepted message creates a work item. If a period limit is used up, the work item is held with `limit`. While [too much work is queued](#limits), the message gets `409 limit_reached`, so send it again later. Nothing is dropped after a `200`. A repeated `webhook-id` within 7 days returns the first firing, whatever its body is.

A disabled trigger answers `not_found`. A trigger takes 60 messages at once and one more each second, and then answers `rate_limited`. Only messages with a valid signature count.

GitHub signs in a way of its own. For its issues, a trigger [knows that way](#issues-at-github). Other services with a signature of their own, and other events of GitHub, need something in front that checks it and signs again. The products' event gateways can do that.

## Issues at GitHub

A trigger with the source `github` turns the issues of one repository into work. GitHub sends to the same address as for a webhook, with its own headers and body. [The guide](../docs/github-issues.md) says what to click, and has every answer that Guild gives.

**The signature.** Guild checks `X-Hub-Signature-256` over the raw body before it reads anything else. The key is the whole text of `signing_secret.secret`. After `rotateTriggerSecret`, the old secret works until the overlap ends. GitHub signs nothing but the body, so Guild also knows a repeat by the body and not by `X-GitHub-Delivery`. The same body within 7 days returns the first firing. A message about an issue that last changed 7 days ago or earlier is left out, so it can never count twice.

**Which messages count.** `events` names them: `issue_opened`, `issue_reopened` and `issue_labeled`. With `label`, only issues that have this label count, and `issue_labeled` only for this label. An issue that is closed does not count, whatever happens to it. Everything else gets `200` with the outcome `left_out` and a `reason`. Guild keeps nothing of it and tells nobody, and it does not count for the limit of messages.

**Which issues start.** Anybody can open an issue in a public repository, so a stranger's issue never starts without a yes.

- An issue starts at once if GitHub calls its author one of `authors`. The default is `owner`, `member` and `collaborator`
- Any other issue waits in the backlog, and Guild asks nobody about it. At most 100 of one trigger wait. With `others` set to `ignore`, it is left out
- It starts when a person puts `label` on it who is not its author, or when somebody calls `startWorkItem`. A label from a program is no yes. With the label, `input` becomes the issue as it is at that moment

`authors` is what GitHub says in `author_association`. It is no proof that somebody may write to the repository.

**One open work item for each issue.** Whatever arrives, in whatever order, an issue has at most one work item of the trigger that is not closed. Another message about it gets `already_open` and changes nothing. Once this work is closed, a new message creates new work. If the issue is closed at GitHub while its work item is in the backlog and nobody ever had it, Guild cancels the work item, and the outcome is `withdrawn`. Work that has started goes on, and Guild leaves it to people to cancel it.

**What the work item has.** Everything comes from the template, except for three things. The title ends with the number of the issue. A resource of the kind `github_issue` leads to it. `input` is a [`GithubIssue`](openapi.json), with the repository, the number, the title, up to 32 KiB of the body, the author and what GitHub says of them, the labels and the address. Guild keeps nothing else of the message. Title and body are [untrusted](security.md#untrusted-text).

**Find the work of an issue.** Call `listWorkItems` with `involves_id` set to the id of the trigger, a slash and the number, such as `trg_01k0…/7`. The id alone finds all work of the trigger.
