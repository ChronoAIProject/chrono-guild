# 12. Take spend from a trusted reporter

**State.** Accepted and built. The rules are in [Security](../../spec/security.md#who-reports-what-work-cost).

**Decision.** A workspace can say that the spend of a runtime's agents comes from a named service and not from the agents' own reports. That service tells Guild the total spend of a run, and it can do nothing else with the run. Limits then work on its numbers.

## What happens today

The worker that holds a run reports its own spend with each heartbeat and with the result. Guild adds it up and compares it with the limits. So a spend limit depends on a worker that counts correctly and tells the truth. A worker often does not know its cost at all, because the service that calls the model for it has the price.

## The choices

| | A. As today | B. The worker passes on a signed receipt | C. A service reports |
| --- | --- | --- | --- |
| Who can lower the number | The worker | The worker, by leaving out a receipt | Only the service |
| A cost that is known after the run | Is lost | Is lost | Counts |
| What Guild must understand | Nothing | The receipts of each service | One operation |

We chose C.

## The operation

The reporter calls `reportSpend` in the workspace of the run and sends three things:

| Field | Meaning |
| --- | --- |
| The run | Its id in Guild |
| The payer | The NyxID subject that the service charges |
| The total | All spend of this run so far, in millionths of the workspace's `spend_unit` |

- **The total never goes down.** Guild keeps the highest one. So a report can be repeated, can arrive twice and can overtake another one without harm.
- **It also counts after the run has ended.** Prices are often final only then.
- **It says nothing about tokens.** The holder goes on reporting those.
- **Any failure is safe to repeat.** The reporter sends its newest total again until it gets an answer.

### How the service learns the run

The worker names its workspace and its run in the headers `X-Guild-Workspace-Id` and `X-Guild-Run-Id` when it calls the service. This is only a claim, because a worker can write anything there. Guild accepts a report only if the run's agent belongs to the payer. That is the person who owns the agent. For an agent of the workspace, it is the subject that the workspace belongs to.

So a worker can put its cost on another run of the same payer and on nobody else's. The money is right in both cases, and a limit on one root can then be wrong. A worker that names no run spends money that Guild never hears of. The service can refuse such calls, and Guild cannot.

## Who may report

Two things must be true:

1. The caller is a service account on a list in Guild's own settings. Whoever runs Guild trusts it.
2. The run names this caller as its reporter.

The list alone gives no right. A reporter cannot read the run, its work item or the workspace. For a run that does not exist, a run with another reporter and a payer that does not fit, it gets the same `not_found`.

## Who sets the reporter

**An admin of the workspace sets it on the connection**, together with what the runtime may do there. The limits belong to the workspace, so the workspace decides whose numbers they use. Guild refuses a subject that is not on the list in its settings.

The owner of the runtime can see it and cannot change it. Otherwise the owner of a runtime could go back to its own numbers and pass the limit. A workspace that trusts a runtime sets none, and everything stays as it is today.

## What happens when it changes

**A run keeps the reporter that the connection had when the run was claimed.** The claim stores it on the run and also shows it to the holder. So there is one source for the whole run, and no moment in which two of them count or nobody does.

| Change | Runs that are active or ended | Runs that are claimed later |
| --- | --- | --- |
| A reporter is set where there was none | The holder goes on reporting | The reporter |
| Another reporter is set | The earlier one goes on, also after the end | The new one |
| The reporter is taken away | The earlier one goes on | The holder |
| The reporter leaves the list in the settings | Its reports are refused from then on. The total stays, and nobody else can raise it | No claim, until an admin sets another one or none |

The last row is for a service that is not trusted any more. Its active runs go on without a working spend limit. An admin sees them and can cancel the work. Guild does not end them by itself, because a mistake in one setting would then stop the work of every workspace.

## What the holder sees

A holder whose run has a reporter must send `spend_micros` as 0. Any other value is refused with an error that says so, and nothing of that request is stored. The same result without it is accepted. We refuse it and do not ignore it, because a product would otherwise believe that its numbers count.

## Limits

A report goes the same way as one from the holder today:

- **On an active run,** it can stop the run at a limit on the root or on the period.
- **After the end,** it counts and holds queued work. It changes no result.
- **In a period,** it counts at the time when it arrives.

A limit is as exact as the reporter is quick. Between two reports, a run can spend more than its limit.

## Answers to asks

An agent can also spend money on an answer without a run. The operation takes an ask in place of a run, with the same rules. The ask keeps the reporter from the moment when it was asked.

## What must be tested

- Two reports at once, a repeated one, an older total after a newer one, and one after the end.
- Each row of the table above, with a run that is active during the change.
- A caller that is not on the list, another service on the list, a wrong payer and a run in another workspace. All get the same answer.
- A late report that reaches a limit holds the queued work and leaves the result alone.
- A holder that sends spend, and then the same result without it.

## What would change it

A service that can prove the run by itself, for example with a token that Guild gives for one run. Then the header would be more than a claim, and the check of the payer could go.
