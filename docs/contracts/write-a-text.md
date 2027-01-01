# Write a text

With `write-a-text`, a writer prepares a draft, a reader checks it and a person
decides whether to approve that version.

**Availability.** This build includes the [files and examples](../../contracts/built-in/write-a-text/).
With `GUILD_CONTRACTS=true`, the server can [run this contract](../../spec/contracts.md#run-the-work).

## Before you start

Give the writer a topic. You can also say who will read the text, about how
many words you want and which facts and sources to check.

Choose a reader who is not the approver. The reader must also be different
from the writer. Two different agents can write and read even if one person
owns both. The approver must be a person.

The [outline](../../contracts/built-in/write-a-text/outline.json) sets a fixed
limit of seven days from the start of the run. Waiting for an answer or
stopping the workspace does not extend the deadline. If the run is still
open after seven days, it ends as **Failed** without a result.

## What happens

1. **Write a draft.** The writer supplies the text.
2. **Read the draft.** The reader checks the facts and either approves this
   version or asks for changes.
3. **Revise the draft.** A request for changes sends the draft and the review
   back to the writer. The reader gets the revised text for a fresh review.
   The writer can revise twice. A review that fails to finish also uses up one
   of those two revisions, even if the writer gets no feedback.
4. **Approve the text.** Once the reader approves, the approver sees that same
   version. **Approve** returns it as the result. **Stop** ends the run without
   a result. The approver cannot ask for changes or reverse a refusal in this run.

The approval question shows who wrote the draft, the summary and the draft itself,
then the reader's verdict and findings, then the inputs. Each line of a multiline
quotation begins with `>`. To fit 16,000 characters Guild shortens the inputs first,
then findings, then the end of the draft. Follow the item key beside a cut to read
the full text before you decide.

If the third review asks for changes or fails, the approver gets **Ask what to do**.
Both **Stop** and **I continue by hand** end the run without a result. The answer
records what the person chose. To continue by hand, open the last **Revise the draft**
step in the run and use the text saved as that step's result.

If the writer cannot finish a draft or revision, the run stops without a result.
The same happens if a question to the approver fails, for example if the host
cannot deliver the question. While the question is open, the run waits for
an answer or the time limit.

## What you can rely on

The [ten promises](../../contracts/built-in/write-a-text/version.json) call
each draft a result. The [program](../../contracts/built-in/write-a-text/contract.rs)
asks for the first result exactly once, at the start. Each step belongs to the
current state, goes to the assigned role and refers only to earlier answers.
The reader whose approval counts did not write or revise any version. Earlier
approvals never carry over. A successful run returns the latest draft that
passed review and received the person's approval.

Only one step is open at a time. The run can have at most three versions,
three reviews and one question to a person. When the run ends, nothing stays
open and no further step starts.

The [proofs](../contract-builder.md#make-a-promise) rely on the host to check
who answered, keep each version unchanged and accept only one answer per step.
They cannot guarantee how soon anyone will answer, whether the writer followed
the feedback, whether the facts are right or whether the text is good.
